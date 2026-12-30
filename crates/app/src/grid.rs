//! Grille de résultat : tri, colonnes masquées ou figées, copie, recherche, saisie en attente.

use crate::colors;
use crate::prelude::*;
use gpui::Div;
use gpui_component::table::{Column as Col, ColumnFixed, ColumnSort, DataTable, TableDelegate, TableEvent, TableState};
use rustquery_core::grid::{copy, CopyAs, Val};
use rustquery_core::result::ResultSet;
use std::collections::BTreeMap;
use std::ops::Range;

const BLOCK: usize = 128;

#[derive(Clone, Default, Debug, PartialEq)]
pub struct RowEdit {
    pub set: BTreeMap<usize, Val>,
    pub deleted: bool,
}

/// Ce que la grille permet d'écrire.
#[derive(Clone, Default)]
pub struct Editing {
    pub def: TableDef,
    pub reason: Option<String>,
}

pub enum GridEvent {
    /// Tri demandé au serveur.
    Sort(Option<(String, bool)>),
    Filter,
    Edited,
    Selected,
    /// Double-clic sur une cellule en lecture seule, ou « Voir le contenu ».
    View { row: usize, col: usize },
    PickForeign { row: usize, col: usize },
    FollowForeign { row: usize, col: usize },
    /// Lignes des autres tables qui désignent celle-ci.
    Linked { row: usize },
    Profile { col: usize },
}

pub struct Data {
    pub engine: Engine,
    pub set: Arc<ResultSet>,
    pub columns: Vec<Column>,
    /// Colonnes affichées, dans l'ordre d'affichage.
    pub shown: Vec<usize>,
    frozen: HashSet<usize>,
    widths: HashMap<usize, Pixels>,
    sort: Option<(usize, bool)>,
    /// Ordre local, quand le tri est fait ici.
    perm: Option<Arc<Vec<u32>>>,
    server_sort: bool,
    cache: HashMap<usize, Vec<Row>>,
    asked: HashSet<usize>,
    grid: WeakEntity<Grid>,
    pub edits: BTreeMap<usize, RowEdit>,
    pub inserts: Vec<BTreeMap<usize, Val>>,
    pub editing: Option<Editing>,
    /// Colonnes des clés primaire et étrangères.
    pk: HashSet<usize>,
    fk: HashSet<usize>,
    input: Option<(usize, usize, Entity<InputState>)>,
    pub filters: HashMap<String, Entity<InputState>>,
    /// Cellules à signaler (comparaison de résultats, recherche).
    pub marks: HashSet<(usize, usize)>,
    /// Nom écrit dans les INSERT copiés.
    pub table: String,
}

type St = TableState<Data>;

impl Data {
    fn base(&self) -> usize {
        self.set.len()
    }
    pub fn count(&self) -> usize {
        self.base() + self.inserts.len()
    }
    fn src(&self, row: usize) -> usize {
        self.perm.as_ref().and_then(|p| p.get(row)).map_or(row, |r| *r as usize)
    }
    fn read(set: &ResultSet, perm: Option<&[u32]>, r: Range<usize>) -> Vec<Row> {
        match perm {
            None => set.rows(r).unwrap_or_default(),
            Some(p) => p.get(r.start..r.end.min(p.len())).unwrap_or(&[]).iter().map(|i| set.rows(*i as usize..*i as usize + 1).ok().and_then(|mut v| v.pop()).unwrap_or_default()).collect(),
        }
    }
    /// Charge le bloc d'une ligne ; un résultat sur disque est lu en tâche de fond.
    fn fetch(&mut self, row: usize, window: &mut Window, cx: &mut Context<St>) {
        let b = row / BLOCK;
        let want = (self.base() - (b * BLOCK).min(self.base())).min(BLOCK);
        if self.cache.get(&b).is_some_and(|v| v.len() >= want) || self.asked.contains(&b) {
            return;
        }
        if self.cache.len() > 64 {
            let near = |k: &usize| k.abs_diff(b) < 8;
            self.cache.retain(|k, _| near(k));
        }
        let r = b * BLOCK..(b + 1) * BLOCK;
        if self.set.on_disk() || self.perm.is_some() {
            self.asked.insert(b);
            let (set, perm) = (self.set.clone(), self.perm.clone());
            bg(window, cx, async move { tokio::task::spawn_blocking(move || (Self::read(&set, perm.as_ref().map(|p| p.as_slice()), r), set, perm)).await }, move |t: &mut St, r, _, _| {
                let d = t.delegate_mut();
                d.asked.remove(&b);
                if let Ok((rows, set, perm)) = r {
                    // Un résultat ou un tri plus récent rend ce bloc caduc.
                    if Arc::ptr_eq(&set, &d.set) && perm.as_ref().map(Arc::as_ptr) == d.perm.as_ref().map(Arc::as_ptr) {
                        d.cache.insert(b, rows);
                    }
                }
            });
        } else {
            let v = Self::read(&self.set, None, r);
            self.cache.insert(b, v);
        }
    }
    /// Valeur lue sur le serveur.
    pub fn original(&self, row: usize, col: usize) -> Option<&Cell> {
        self.cache.get(&(row / BLOCK))?.get(row % BLOCK)?.get(col)
    }
    pub fn original_row(&self, row: usize) -> Row {
        if let Some(r) = self.cache.get(&(row / BLOCK)).and_then(|b| b.get(row % BLOCK)) {
            let mut r = r.clone();
            r.resize(self.columns.len(), Cell::Null);
            return r;
        }
        Self::read(&self.set, self.perm.as_ref().map(|p| p.as_slice()), row..row + 1).pop().unwrap_or_default()
    }
    /// Valeur affichée, saisie comprise.
    pub fn shown_value(&self, row: usize, col: usize) -> Option<Val> {
        if row >= self.base() {
            return Some(self.inserts.get(row - self.base())?.get(&col).cloned().unwrap_or(Val::Default));
        }
        if let Some(v) = self.edits.get(&self.src(row)).and_then(|e| e.set.get(&col)) {
            return Some(v.clone());
        }
        self.original(row, col).cloned().map(Val::Set)
    }
    fn deleted(&self, row: usize) -> bool {
        row < self.base() && self.edits.get(&self.src(row)).is_some_and(|e| e.deleted)
    }
    pub fn pending(&self) -> usize {
        self.edits.len() + self.inserts.len()
    }
    pub fn editable(&self) -> bool {
        self.editing.as_ref().is_some_and(|e| e.reason.is_none())
    }
    pub fn col_def(&self, col: usize) -> Option<&ColumnDef> {
        let n = &self.columns.get(col)?.name;
        self.editing.as_ref()?.def.column(n)
    }
    pub fn set_cell(&mut self, row: usize, col: usize, v: Val) {
        if row >= self.base() {
            let k = row - self.base();
            if let Some(i) = self.inserts.get_mut(k) {
                i.insert(col, v);
            }
            return;
        }
        let same = matches!((&v, self.original(row, col)), (Val::Set(a), Some(b)) if a == b || (a.is_null() == b.is_null() && a.display() == b.display()));
        let k = self.src(row);
        let e = self.edits.entry(k).or_default();
        if same {
            e.set.remove(&col);
        } else {
            e.set.insert(col, v);
        }
        if e.set.is_empty() && !e.deleted {
            self.edits.remove(&k);
        }
    }
    pub fn toggle_delete(&mut self, rows: impl Iterator<Item = usize>) {
        let base = self.base();
        let mut gone = vec![];
        for r in rows {
            if r >= base {
                gone.push(r - base);
            } else {
                let k = self.src(r);
                let e = self.edits.entry(k).or_default();
                e.deleted = !e.deleted;
                if !e.deleted && e.set.is_empty() {
                    self.edits.remove(&k);
                }
            }
        }
        gone.sort();
        for g in gone.into_iter().rev() {
            if g < self.inserts.len() {
                self.inserts.remove(g);
            }
        }
    }
    /// Repère les colonnes de clé, une fois pour toutes les cellules.
    fn mark_keys(&mut self) {
        let Some(e) = &self.editing else { return };
        let at = |f: &dyn Fn(&String) -> bool| self.columns.iter().enumerate().filter(|(_, c)| f(&c.name)).map(|(i, _)| i).collect();
        let (pk, fk) = (at(&|n| e.def.primary_key.contains(n)), at(&|n| e.def.foreign_keys.iter().any(|k| k.columns.contains(n))));
        (self.pk, self.fk) = (pk, fk);
    }
    fn width(&self, col: usize) -> Pixels {
        if let Some(w) = self.widths.get(&col) {
            return *w;
        }
        let c = &self.columns[col];
        let data = self.cache.get(&0).map(|b| b.iter().take(40).filter_map(|r| r.get(col)).map(|v| v.preview(50).chars().count()).max().unwrap_or(0)).unwrap_or(8);
        let keys = self.pk.contains(&col) as usize + self.fk.contains(&col) as usize;
        let head = c.name.chars().count() + if self.server_sort { c.type_name.chars().count().min(18) + 1 } else { 0 } + keys * 3 + 3;
        px((data.max(head) as f32 * 7.6 + 18.).clamp(70., 380.))
    }
}

impl TableDelegate for Data {
    fn columns_count(&self, _: &App) -> usize {
        self.shown.len()
    }
    fn rows_count(&self, _: &App) -> usize {
        self.count()
    }
    fn column(&self, ix: usize, _: &App) -> Col {
        let i = self.shown[ix];
        let c = &self.columns[i];
        let mut o = Col::new(Str::from(format!("{i}")), Str::from(c.name.clone())).width(self.width(i)).min_width(px(40.)).max_width(px(2000.));
        o = match self.sort {
            Some((s, desc)) if s == i => o.sort(if desc { ColumnSort::Descending } else { ColumnSort::Ascending }),
            _ => o.sortable(),
        };
        if self.frozen.contains(&i) {
            o = o.fixed(ColumnFixed::Left);
        }
        if c.kind.numeric() {
            o = o.text_right();
        }
        o
    }
    fn perform_sort(&mut self, ix: usize, sort: ColumnSort, window: &mut Window, cx: &mut Context<St>) {
        let col = self.shown[ix];
        self.sort = match sort {
            ColumnSort::Default => None,
            s => Some((col, s == ColumnSort::Descending)),
        };
        let g = self.grid.clone();
        if self.server_sort {
            let s = self.sort.map(|(c, d)| (self.columns[c].name.clone(), d));
            window.defer(cx, move |_, cx| drop(g.update(cx, |_, cx| cx.emit(GridEvent::Sort(s)))));
        } else if let Some((c, d)) = self.sort {
            let set = self.set.clone();
            bg(window, cx, async move { tokio::task::spawn_blocking(move || (set.order_by(c, d), set)).await }, move |t: &mut St, r, _, cx| {
                let x = t.delegate_mut();
                if let Ok((Ok(p), set)) = r {
                    if x.sort == Some((c, d)) && Arc::ptr_eq(&set, &x.set) {
                        x.perm = Some(Arc::new(p));
                        x.cache.clear();
                        x.asked.clear();
                    }
                }
                cx.notify();
            });
        } else {
            self.perm = None;
            self.cache.clear();
            self.asked.clear();
        }
    }
    fn fit_column(&mut self, ix: usize, _: &mut Window, _: &mut Context<St>) -> Option<Pixels> {
        let i = self.shown[ix];
        let n = self.cache.values().flatten().filter_map(|r| r.get(i)).map(|v| v.preview(300).chars().count()).max().unwrap_or(0).max(self.columns[i].name.chars().count() + 3);
        Some(px(n as f32 * 7.6 + 10.))
    }
    fn move_column(&mut self, a: usize, b: usize, _: &mut Window, _: &mut Context<St>) {
        let c = self.shown.remove(a);
        self.shown.insert(b.min(self.shown.len()), c);
    }
    fn render_th(&mut self, ix: usize, _: &mut Window, cx: &mut Context<St>) -> impl IntoElement {
        let i = self.shown[ix];
        let c = &self.columns[i];
        let tint = colors::type_color(c.kind, cx);
        let mark = |id: &'static str, icon: I, color: Hsla, tip: &'static str| div().id((id, ix)).flex_shrink_0().tooltip(move |w, cx| gpui_component::tooltip::Tooltip::new(tip).build(w, cx)).child(Icon::new(icon).xsmall().text_color(color));
        v_flex()
            .w_full()
            .min_w_0()
            .gap_0p5()
            .child(h_flex().gap_1().min_w_0().when(self.pk.contains(&i), |d| d.child(mark("pk", I::KeyRound, colors::primary_key(cx), tr("Clé primaire", "Primary key")))).when(self.fk.contains(&i), |d| d.child(mark("fk", I::Link, colors::foreign_key(cx), tr("Clé étrangère", "Foreign key")))).child(div().truncate().font_semibold().when_some(tint, |d, c| d.text_color(c)).child(c.name.clone())).when(self.server_sort, |d| d.child(div().truncate().text_xs().text_color(cx.theme().muted_foreground).child(c.type_name.clone()))))
            .when_some(self.filters.get(&c.name), |d, f| d.child(div().id(("filter", ix)).on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation()).on_click(|_, _, cx| cx.stop_propagation()).child(Input::new(f).xsmall().cleanable(true))))
    }
    fn th_bg(&self, ix: usize, cx: &App) -> Option<gpui::Background> {
        let i = *self.shown.get(ix)?;
        // Une clé se détache par un fond plus soutenu.
        let key = if self.pk.contains(&i) { Some(colors::primary_key(cx)) } else if self.fk.contains(&i) { Some(colors::foreign_key(cx)) } else { None };
        key.map(|c| c.opacity(0.22)).or_else(|| colors::type_color(self.columns[i].kind, cx).map(|c| c.opacity(0.1))).map(Into::into)
    }
    fn render_tr(&mut self, row: usize, _: &mut Window, cx: &mut Context<St>) -> gpui::Stateful<Div> {
        let c = if self.deleted(row) {
            Some(cx.theme().danger.opacity(0.15))
        } else if row >= self.base() {
            Some(cx.theme().success.opacity(0.12))
        } else {
            None
        };
        div().id(("row", row)).when_some(c, |d, c| d.bg(c))
    }
    fn render_td(&mut self, row: usize, ix: usize, window: &mut Window, cx: &mut Context<St>) -> impl IntoElement {
        let col = self.shown[ix];
        if let Some((r, c, i)) = &self.input {
            if (*r, *c) == (row, col) {
                return div().w_full().on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation()).child(Input::new(i).xsmall()).into_any_element();
            }
        }
        if row < self.base() {
            self.fetch(row, window, cx);
        }
        let muted = cx.theme().muted_foreground;
        let tag = |t: &'static str| div().text_color(muted.opacity(0.7)).italic().child(t);
        let el = match self.shown_value(row, col) {
            None => div().text_color(muted).child("…"),
            Some(Val::Default) => tag(tr("par défaut", "default")),
            Some(Val::Set(Cell::Null)) => tag("NULL"),
            Some(Val::Set(Cell::Text(s))) if s.is_empty() => tag(tr("vide", "empty")),
            Some(Val::Set(Cell::Bool(b))) => div().child(if b { "true" } else { "false" }),
            Some(Val::Set(v)) => div().truncate().child(v.preview(300)),
        };
        let edited = row < self.base() && self.edits.get(&self.src(row)).is_some_and(|e| e.set.contains_key(&col));
        let mark = self.marks.contains(&(row, col));
        let (pk, fk) = (self.pk.contains(&col), self.fk.contains(&col));
        let el = el.w_full().when(self.columns[col].kind.numeric(), |d| d.text_right()).when(self.deleted(row), |d| d.line_through()).when(edited || mark, |d| d.bg(cx.theme().warning.opacity(0.25)).rounded_sm().px_1());
        let filled = matches!(self.shown_value(row, col), Some(Val::Set(ref v)) if !v.is_null());
        if !(pk || fk) || !filled {
            return el.into_any_element();
        }
        // Au survol d'une clé, un bouton mène aux lignes liées.
        let go = |id: &'static str, icon: I, tip: &'static str, e: fn(usize, usize) -> GridEvent| {
            let g = self.grid.clone();
            div()
                .id((id, row * 4096 + ix))
                .p_0p5()
                .rounded_sm()
                .cursor_pointer()
                .hover(|d| d.bg(cx.theme().secondary_hover))
                .tooltip(move |w, cx| gpui_component::tooltip::Tooltip::new(tip).build(w, cx))
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    let g = g.clone();
                    window.defer(cx, move |_, cx| drop(g.update(cx, |_, cx| cx.emit(e(row, col)))));
                })
                .child(Icon::new(icon).xsmall())
        };
        let name = Str::from(format!("key-{row}-{ix}"));
        let left = self.columns[col].kind.numeric();
        div()
            .group(name.clone())
            .relative()
            .w_full()
            .child(el.when(fk, |d| d.text_color(colors::foreign_key(cx))).when(pk, |d| d.font_semibold()))
            .child(
                h_flex()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .map(|d| if left { d.left_0() } else { d.right_0() })
                    .bg(cx.theme().secondary)
                    .rounded_sm()
                    .invisible()
                    .group_hover(name, |d| d.visible())
                    .when(fk, |d| d.child(go("follow", I::ArrowUpRight, tr("Ouvrir la ligne liée dans un nouvel onglet", "Open the linked row in a new tab"), |row, col| GridEvent::FollowForeign { row, col })))
                    .when(pk, |d| d.child(go("linked", I::Network, tr("Voir cette valeur dans les tables liées", "Show this value in linked tables"), |row, _| GridEvent::Linked { row }))),
            )
            .into_any_element()
    }
    fn visible_rows_changed(&mut self, r: Range<usize>, window: &mut Window, cx: &mut Context<St>) {
        let n = self.base();
        for row in [r.start, r.end + 60] {
            if row < n {
                self.fetch(row, window, cx);
            }
        }
    }
    fn cell_text(&self, row: usize, ix: usize, _: &App) -> String {
        match self.shown_value(row, self.shown[ix]) {
            Some(Val::Set(v)) => v.str(),
            _ => String::new(),
        }
    }
    fn cell_label(&self, row: usize, ix: usize, cx: &App) -> Option<Str> {
        Some(self.cell_text(row, ix, cx).chars().take(200).collect::<String>().into())
    }
    fn context_menu(&mut self, row: usize, m: PopupMenu, _: &mut Window, cx: &mut Context<St>) -> PopupMenu {
        let g = self.grid.clone();
        let cell = cx.entity().read_with(cx, |_, _| ());
        let _ = cell;
        Grid::menu(g, row, m, self)
    }
    fn render_empty(&mut self, _: &mut Window, cx: &mut Context<St>) -> impl IntoElement {
        let t = if self.set.complete() { tr("Aucune ligne", "No rows") } else { tr("En attente des lignes…", "Waiting for rows…") };
        div().w_full().p_4().text_center().text_color(cx.theme().muted_foreground).child(t)
    }
}

pub struct Grid {
    pub table: Entity<St>,
    find: Option<(Entity<InputState>, Option<Entity<InputState>>)>,
    last_len: usize,
    last_cols: usize,
    /// Cellule du dernier clic droit.
    right: (usize, usize),
    _subs: Vec<Subscription>,
    edit_sub: Option<Subscription>,
}
impl EventEmitter<GridEvent> for Grid {}

impl Grid {
    pub fn new(engine: Engine, set: Arc<ResultSet>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let columns = set.columns();
        let d = Data { engine, shown: (0..columns.len()).collect(), columns, set, frozen: HashSet::new(), widths: HashMap::new(), sort: None, perm: None, server_sort: false, cache: HashMap::new(), asked: HashSet::new(), grid: cx.entity().downgrade(), edits: BTreeMap::new(), inserts: vec![], editing: None, pk: HashSet::new(), fk: HashSet::new(), input: None, filters: HashMap::new(), marks: HashSet::new(), table: "table".into() };
        let table = cx.new(|cx| {
            let mut s = TableState::new(d, window, cx).cell_selectable(true).col_movable(true).sortable(true);
            // Le premier bloc donne la largeur des colonnes.
            if !s.delegate().set.on_disk() {
                let d = s.delegate_mut();
                let v = Data::read(&d.set, None, 0..BLOCK);
                d.cache.insert(0, v);
                s.refresh(cx);
            }
            s
        });
        let _subs = vec![cx.subscribe_in(&table, window, Self::on_table)];
        Grid { table, find: None, last_len: 0, last_cols: 0, right: (0, 0), _subs, edit_sub: None }
    }

    pub fn data<'a>(&self, cx: &'a App) -> &'a Data {
        self.table.read(cx).delegate()
    }
    pub fn update<R>(&self, cx: &mut Context<Self>, f: impl FnOnce(&mut Data) -> R) -> R {
        self.table.update(cx, |t, cx| {
            cx.notify();
            f(t.delegate_mut())
        })
    }

    /// Prépare l'affichage d'une table : tri et filtres au serveur, saisie.
    pub fn for_table(&mut self, def: &TableDef, reason: Option<String>, name: String, window: &mut Window, cx: &mut Context<Self>) {
        self.update(cx, |d| {
            d.server_sort = true;
            d.table = name;
            d.editing = Some(Editing { def: def.clone(), reason });
            d.mark_keys();
        });
        // Les largeurs dépendent du type affiché dans l'en-tête.
        self.table.update(cx, |t, cx| t.refresh(cx));
        self.sync_filters(window, cx);
    }

    fn sync_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let names: Vec<String> = {
            let d = self.data(cx);
            d.columns.iter().map(|c| c.name.clone()).filter(|n| !d.filters.contains_key(n)).collect()
        };
        for n in names {
            let i = text("", tr("filtrer", "filter"), window, cx);
            self._subs.push(cx.subscribe(&i, |_, i, e: &InputEvent, cx| {
                // La croix vide le champ sans le quitter : elle retire le filtre tout de suite.
                if matches!(e, InputEvent::PressEnter { .. } | InputEvent::Blur) || matches!(e, InputEvent::Change) && val(&i, cx).is_empty() {
                    cx.emit(GridEvent::Filter);
                }
            }));
            self.update(cx, |d| drop(d.filters.insert(n, i)));
        }
    }

    /// Filtres saisis dans l'en-tête.
    pub fn filter_texts(&self, cx: &App) -> Vec<(String, String)> {
        let d = self.data(cx);
        let mut v: Vec<_> = d.filters.iter().map(|(n, i)| (n.clone(), val(i, cx))).filter(|x| !x.1.trim().is_empty()).collect();
        v.sort();
        v
    }

    /// Remplace les données en gardant colonnes, largeurs et tri.
    pub fn set_result(&mut self, set: Arc<ResultSet>, window: &mut Window, cx: &mut Context<Self>) {
        self.table.update(cx, |t, cx| {
            let d = t.delegate_mut();
            let cols = set.columns();
            if cols.iter().map(|c| &c.name).ne(d.columns.iter().map(|c| &c.name)) {
                d.shown = (0..cols.len()).collect();
                d.frozen.clear();
                d.widths.clear();
            }
            d.columns = cols;
            d.mark_keys();
            d.set = set;
            d.perm = None;
            d.cache.clear();
            d.asked.clear();
            d.edits.clear();
            d.inserts.clear();
            d.marks.clear();
            d.input = None;
            if !d.set.on_disk() {
                let v = Data::read(&d.set, None, 0..BLOCK);
                d.cache.insert(0, v);
            }
            t.refresh(cx);
        });
        if self.data(cx).server_sort {
            self.sync_filters(window, cx);
        }
        cx.notify();
    }

    /// De nouvelles lignes sont arrivées.
    pub fn grew(&mut self, cx: &mut Context<Self>) {
        let set = self.data(cx).set.clone();
        let (n, c) = (set.len(), set.columns().len());
        if (n, c) == (self.last_len, self.last_cols) {
            return;
        }
        let first = self.last_len == 0;
        let new_cols = c != self.data(cx).columns.len();
        (self.last_len, self.last_cols) = (n, c);
        self.table.update(cx, |t, cx| {
            let d = t.delegate_mut();
            if new_cols {
                let old = d.columns.len();
                d.columns = set.columns();
                d.shown.extend(old..c);
                // Les documents suivants ont pu ajouter des champs aux premiers.
                d.cache.clear();
            }
            if first && !d.set.on_disk() {
                let v = Data::read(&d.set, None, 0..BLOCK);
                d.cache.insert(0, v);
            }
            if new_cols || first {
                t.refresh(cx);
            }
            cx.notify();
        });
    }

    fn on_table(&mut self, _: &Entity<St>, e: &TableEvent, window: &mut Window, cx: &mut Context<Self>) {
        match e {
            TableEvent::DoubleClickedCell(r, c) => {
                let col = self.data(cx).shown[*c];
                self.edit(*r, col, None, window, cx);
            }
            TableEvent::RightClickedCell(r, c) => self.right = (*r, self.data(cx).shown.get(*c).copied().unwrap_or(0)),
            TableEvent::SelectCell(..) => {
                if self.data(cx).input.is_some() {
                    self.commit_input(cx);
                }
                cx.emit(GridEvent::Selected);
            }
            TableEvent::ColumnWidthsChanged(w) => {
                let w = w.clone();
                self.update(cx, |d| {
                    for (i, w) in w.iter().enumerate() {
                        if let Some(c) = d.shown.get(i) {
                            d.widths.insert(*c, *w);
                        }
                    }
                });
            }
            _ => {}
        }
    }

    /// Ouvre la saisie d'une cellule, ou sa vue si elle est longue ou en lecture seule.
    pub fn edit(&mut self, row: usize, col: usize, start: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_input(cx);
        let d = self.data(cx);
        let long = |s: &str| s.len() > 200 || s.contains('\n');
        let kind = d.columns.get(col).map(|c| c.kind).unwrap_or_default();
        let v = d.shown_value(row, col);
        let text = match &v {
            Some(Val::Set(c)) => c.str(),
            _ => String::new(),
        };
        if !d.editable() || d.col_def(col).is_none_or(|c| c.generated.is_some()) || long(&text) || matches!(kind, Kind::Json | Kind::Xml | Kind::Binary | Kind::Document) || matches!(v, Some(Val::Set(Cell::Json(ref j))) if j.is_object() || j.is_array()) {
            cx.emit(GridEvent::View { row, col });
            return;
        }
        let typed = start.is_some();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(Str::from(start.unwrap_or(text))));
        input.update(cx, |i, cx| i.focus(window, cx));
        if !typed {
            window.dispatch_action(Box::new(gpui_component::input::SelectAll), cx);
        }
        self.edit_sub = Some(cx.subscribe_in(&input, window, |t, _, e: &InputEvent, window, cx| match e {
            InputEvent::PressEnter { .. } => {
                t.commit_input(cx);
                let h = t.table.focus_handle(cx);
                h.focus(window, cx);
            }
            InputEvent::Blur => t.commit_input(cx),
            _ => {}
        }));
        self.update(cx, |d| d.input = Some((row, col, input)));
    }

    /// Range la saisie en cours dans les modifications en attente.
    pub fn commit_input(&mut self, cx: &mut Context<Self>) {
        let Some((row, col, i)) = self.update(cx, |d| d.input.take()) else { return };
        let s = val(&i, cx);
        self.update(cx, |d| {
            let old = match d.shown_value(row, col) {
                Some(Val::Set(c)) => c.display(),
                _ => None,
            };
            // Rien de tapé dans une cellule NULL ou par défaut : elle le reste.
            if old.clone().unwrap_or_default() == s {
                return;
            }
            if let Some(def) = d.col_def(col).cloned() {
                let v = rustquery_core::grid::parse_input(d.engine, &def, &s);
                d.set_cell(row, col, Val::Set(v));
            }
        });
        cx.emit(GridEvent::Edited);
    }

    pub fn put(&mut self, row: usize, col: usize, v: Val, cx: &mut Context<Self>) {
        self.update(cx, |d| d.set_cell(row, col, v));
        cx.emit(GridEvent::Edited);
    }

    /// Ligne et colonne courantes, colonne au sens des données.
    pub fn current(&self, cx: &App) -> Option<(usize, usize)> {
        let t = self.table.read(cx);
        let (r, c) = t.selected_cell()?;
        Some((r, *t.delegate().shown.get(c)?))
    }
    pub fn go(&mut self, row: usize, col: usize, cx: &mut Context<Self>) {
        self.table.update(cx, |t, cx| {
            if let Some(c) = t.delegate().shown.iter().position(|x| *x == col) {
                t.set_selected_cell(row, c, cx);
                t.scroll_to_row(row, cx);
                t.scroll_to_col(c, cx);
            }
        });
    }

    fn selection(&self, cx: &App) -> (Range<usize>, Vec<usize>) {
        let t = self.table.read(cx);
        let d = t.delegate();
        match t.selected_cells() {
            Some((r, c)) => (r, d.shown[c.start.min(d.shown.len())..c.end.min(d.shown.len())].to_vec()),
            None => match t.selected_row() {
                Some(r) => (r..r + 1, d.shown.clone()),
                None => (self.right.0..self.right.0 + 1, d.shown.clone()),
            },
        }
    }

    /// Copie la sélection, lue en tâche de fond (DON-05).
    pub fn copy_as(&mut self, how: CopyAs, header: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (rows, cols) = self.selection(cx);
        let d = self.data(cx);
        let (set, perm, columns, e, name, base) = (d.set.clone(), d.perm.clone(), d.columns.clone(), d.engine, d.table.clone(), d.base());
        // Les valeurs saisies et pas encore appliquées sont copiées telles qu'affichées.
        let mut over: HashMap<(usize, usize), Cell> = HashMap::new();
        if d.pending() > 0 {
            for r in rows.clone() {
                for c in &cols {
                    if let (true, Some(Val::Set(v))) = (r >= base || d.edits.contains_key(&d.src(r)), d.shown_value(r, *c)) {
                        over.insert((r, *c), v);
                    }
                }
            }
        }
        bg(
            window,
            cx,
            async move {
                tokio::task::spawn_blocking(move || {
                    let mut out = Data::read(&set, perm.as_ref().map(|p| p.as_slice()), rows.start..rows.end.min(base));
                    out.resize(rows.len(), vec![]);
                    let out: Vec<Row> = out.into_iter().enumerate().map(|(i, r)| cols.iter().map(|c| over.remove(&(rows.start + i, *c)).or(r.get(*c).cloned()).unwrap_or_default()).collect()).collect();
                    let columns: Vec<Column> = cols.iter().map(|c| columns[*c].clone()).collect();
                    if how == CopyAs::Text && out.len() == 1 && columns.len() == 1 && !header { out[0][0].str() } else { copy(e, &name, &columns, &out, how, header) }
                })
                .await
                .unwrap_or_default()
            },
            |_, s, _, cx| copy_text(s, cx),
        );
    }

    /// Menu des colonnes : afficher, masquer, figer (DON-01).
    pub fn columns_menu(this: &Entity<Self>, m: PopupMenu, cx: &App) -> PopupMenu {
        let d = this.read(cx).data(cx);
        let all = this.clone();
        let mut m = m.scrollable(true).max_h(px(420.)).item(PopupMenuItem::new(tr("Tout afficher", "Show all")).on_click(move |_, _, cx| {
            all.update(cx, |g, cx| g.columns(cx, |d| {
                d.shown = (0..d.columns.len()).collect();
                d.frozen.clear();
            }))
        }));
        m = m.separator();
        for (i, c) in d.columns.iter().enumerate() {
            let this = this.clone();
            let on = d.shown.contains(&i);
            m = m.item(PopupMenuItem::new(Str::from(c.name.clone())).checked(on).on_click(move |_, _, cx| {
                this.update(cx, |g, cx| {
                    g.columns(cx, |d| {
                        if on {
                            if d.shown.len() > 1 {
                                d.shown.retain(|x| *x != i);
                            }
                        } else {
                            let at = d.shown.iter().position(|x| *x > i).unwrap_or(d.shown.len());
                            d.shown.insert(at, i);
                        }
                    })
                })
            }));
        }
        m
    }

    fn columns(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Data)) {
        self.table.update(cx, |t, cx| {
            let d = t.delegate_mut();
            f(d);
            // Les colonnes figées passent devant.
            let fr = d.frozen.clone();
            d.shown.sort_by_key(|c| !fr.contains(c));
            t.refresh(cx);
        });
        cx.notify();
    }

    fn menu(g: WeakEntity<Self>, row: usize, m: PopupMenu, d: &Data) -> PopupMenu {
        // L'entité est en cours de lecture : tout est différé au clic.
        let on = |f: fn(&mut Grid, usize, usize, &mut Window, &mut Context<Grid>)| {
            let g = g.clone();
            move |w: &mut Window, cx: &mut App| {
                let _ = g.update(cx, |t, cx| {
                    let col = t.right.1;
                    f(t, row, col, w, cx)
                });
            }
        };
        let edit = d.editable();
        let table = d.editing.is_some();
        let mut m = m.item(item(I::Expand, tr("Voir le contenu", "View content"), on(|_, row, col, _, cx| cx.emit(GridEvent::View { row, col })))).separator();
        for (l, h) in [(tr("Copier", "Copy"), CopyAs::Text), (tr("Copier en CSV", "Copy as CSV"), CopyAs::Csv), (tr("Copier en JSON", "Copy as JSON"), CopyAs::Json), (tr("Copier en INSERT", "Copy as INSERT"), CopyAs::Insert)] {
            let g = g.clone();
            m = m.item(item(I::Copy, l, move |w, cx| drop(g.update(cx, |t, cx| t.copy_as(h, h == CopyAs::Csv, w, cx)))));
        }
        let g2 = g.clone();
        m = m.item(item(I::Copy, tr("Copier avec les en-têtes", "Copy with headers"), move |w, cx| drop(g2.update(cx, |t, cx| t.copy_as(CopyAs::Text, true, w, cx))))).separator();
        if edit {
            m = m
                .item(item(I::Ban, tr("Mettre à NULL", "Set to NULL"), on(|t, row, col, _, cx| t.put(row, col, Val::Set(Cell::Null), cx))))
                .item(item(I::RotateCcw, tr("Mettre la valeur par défaut", "Set to default"), on(|t, row, col, _, cx| t.put(row, col, Val::Default, cx))))
                .item(item(I::TextCursorInput, tr("Mettre un texte vide", "Set to empty text"), on(|t, row, col, _, cx| t.put(row, col, Val::Set(Cell::text("")), cx))))
                .item(item(I::Trash, tr("Supprimer ou garder la ligne", "Delete or keep row"), on(|t, row, _, _, cx| {
                    let (r, _) = t.selection(cx);
                    let r = if r.contains(&row) { r } else { row..row + 1 };
                    t.update(cx, |d| d.toggle_delete(r));
                    cx.emit(GridEvent::Edited);
                })))
                .separator();
        }
        if table {
            if edit {
                m = m.item(item(I::ListTree, tr("Choisir dans la table liée…", "Pick from linked table…"), on(|_, row, col, _, cx| cx.emit(GridEvent::PickForeign { row, col }))));
            }
            m = m.item(item(I::ArrowRight, tr("Aller à la ligne liée", "Go to linked row"), on(|_, row, col, _, cx| cx.emit(GridEvent::FollowForeign { row, col })))).item(item(I::Network, tr("Voir dans les tables liées…", "Show in linked tables…"), on(|_, row, _, _, cx| cx.emit(GridEvent::Linked { row })))).item(item(I::ChartColumn, tr("Profil de la colonne", "Column profile"), on(|_, _, col, _, cx| cx.emit(GridEvent::Profile { col })))).separator();
        }
        m.item(item(I::EyeOff, tr("Masquer la colonne", "Hide column"), on(|t, _, col, _, cx| t.columns(cx, |d| if d.shown.len() > 1 { d.shown.retain(|c| *c != col) }))))
            .item(item(I::Pin, tr("Figer ou libérer la colonne", "Freeze or release column"), on(|t, _, col, _, cx| {
                t.columns(cx, |d| {
                    if !d.frozen.remove(&col) {
                        d.frozen.insert(col);
                    }
                })
            })))
    }

    // ------------------------------------------------ recherche (DON-10)

    pub fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.find.is_none() {
            let f = text("", tr("Rechercher", "Find"), window, cx);
            let r = self.data(cx).editable().then(|| text("", tr("Remplacer par", "Replace with"), window, cx));
            self._subs.push(cx.subscribe_in(&f, window, |t, _, e: &InputEvent, window, cx| {
                if matches!(e, InputEvent::PressEnter { .. }) {
                    t.find_next(window, cx);
                }
            }));
            self.find = Some((f, r));
        }
        if let Some((f, _)) = &self.find {
            f.update(cx, |i, cx| i.focus(window, cx));
        }
        cx.notify();
    }

    fn find_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((f, _)) = &self.find else { return };
        let s = val(f, cx);
        if s.is_empty() {
            return;
        }
        let d = self.data(cx);
        // Le tri local change l'ordre des lignes : on cherche dans l'ordre affiché.
        let (set, perm) = (d.set.clone(), d.perm.clone());
        let from = self.current(cx).map(|(r, c)| (r, c + 1)).unwrap_or((0, 0));
        bg(
            window,
            cx,
            async move {
                tokio::task::spawn_blocking(move || {
                    let Some(p) = perm else {
                        return set.find(&s, from, false).ok().flatten().or_else(|| set.find(&s, (0, 0), false).ok().flatten());
                    };
                    let low = s.to_lowercase();
                    let mut hit = None;
                    for (k, i) in p.iter().enumerate() {
                        let r = set.rows(*i as usize..*i as usize + 1).ok()?.pop()?;
                        for (c, v) in r.iter().enumerate() {
                            if v.display().is_some_and(|x| x.to_lowercase().contains(&low)) {
                                if (k, c) >= from {
                                    return Some((k, c));
                                }
                                hit.get_or_insert((k, c));
                            }
                        }
                    }
                    hit
                })
                .await
                .ok()
                .flatten()
            },
            |t, r, window, cx| match r {
                Some((r, c)) => t.go(r, c, cx),
                None => warn(tr("Texte introuvable", "Text not found"), window, cx),
            },
        );
    }

    /// Remplace dans toutes les lignes affichées ; les changements restent en attente jusqu'à « Appliquer ».
    fn replace_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((f, Some(r))) = &self.find else { return };
        let (f, r) = (val(f, cx), val(r, cx));
        if f.is_empty() {
            return;
        }
        let n = self.update(cx, |d| {
            let mut n = 0;
            for row in 0..d.count() {
                if row < d.base() && !d.cache.contains_key(&(row / BLOCK)) {
                    let b = row / BLOCK;
                    let v = Data::read(&d.set, d.perm.as_ref().map(|p| p.as_slice()), b * BLOCK..(b + 1) * BLOCK);
                    d.cache.insert(b, v);
                }
                for col in d.shown.clone() {
                    let Some(def) = d.col_def(col).filter(|c| c.generated.is_none()).cloned() else { continue };
                    if let Some(Val::Set(v @ (Cell::Text(_) | Cell::Int(_) | Cell::Float(_)))) = d.shown_value(row, col) {
                        let s = v.str();
                        if s.contains(&f) {
                            let v = rustquery_core::grid::parse_input(d.engine, &def, &s.replace(&f, &r));
                            d.set_cell(row, col, Val::Set(v));
                            n += 1;
                        }
                    }
                }
            }
            n
        });
        cx.emit(GridEvent::Edited);
        toast(format!("{n} {}", tr("cellule(s) modifiée(s), à appliquer", "cell(s) changed, to be applied")), window, cx);
    }

    /// Modifications en attente, prêtes pour le cœur.
    pub fn changes(&self, cx: &App) -> Vec<rustquery_core::grid::Change> {
        use rustquery_core::grid::Change;
        let d = self.data(cx);
        let name = |m: &BTreeMap<usize, Val>| m.iter().map(|(c, v)| (d.columns[*c].name.clone(), v.clone())).collect::<Vec<_>>();
        let mut out = vec![];
        for (r, e) in &d.edits {
            let old = d.original_row(*r);
            out.push(if e.deleted { Change::Delete { old } } else { Change::Update { old, set: name(&e.set) } });
        }
        out.extend(d.inserts.iter().map(|i| Change::Insert { values: name(i) }));
        out
    }

    pub fn add_row(&mut self, copy: Option<usize>, cx: &mut Context<Self>) {
        let n = self.update(cx, |d| {
            let mut m = BTreeMap::new();
            if let Some(r) = copy {
                for c in 0..d.columns.len() {
                    let ok = d.col_def(c).is_some_and(|c| !c.auto_increment && c.generated.is_none() && c.name != "_id");
                    if let (true, Some(v)) = (ok, d.shown_value(r, c)) {
                        m.insert(c, v);
                    }
                }
            }
            d.inserts.push(m);
            d.count() - 1
        });
        let c = self.data(cx).shown.first().copied().unwrap_or(0);
        self.go(n, c, cx);
        cx.emit(GridEvent::Edited);
    }

    pub fn discard(&mut self, cx: &mut Context<Self>) {
        self.update(cx, |d| {
            d.edits.clear();
            d.inserts.clear();
            d.input = None;
        });
        cx.emit(GridEvent::Edited);
    }

    fn key(&mut self, e: &gpui::KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &e.keystroke;
        let typing = self.data(cx).input.is_some();
        if typing && k.key == "escape" {
            self.update(cx, |d| d.input = None);
            cx.stop_propagation();
            return cx.notify();
        }
        if typing || !self.table.focus_handle(cx).is_focused(window) || k.modifiers.control || k.modifiers.alt || k.modifiers.platform {
            return;
        }
        let Some((r, c)) = self.current(cx) else { return };
        match k.key.as_str() {
            "enter" | "f2" => self.edit(r, c, None, window, cx),
            "delete" if self.data(cx).editable() => self.put(r, c, Val::Set(Cell::Null), cx),
            _ => match &k.key_char {
                Some(s) if self.data(cx).editable() && !s.is_empty() && !s.chars().any(|c| c.is_control()) => {
                    let s = s.clone();
                    self.edit(r, c, Some(s), window, cx)
                }
                _ => return,
            },
        }
        cx.stop_propagation();
    }
}

impl Focusable for Grid {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.table.focus_handle(cx)
    }
}

impl Render for Grid {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let filters = !self.data(cx).filters.is_empty();
        v_flex()
            .size_full()
            .on_key_down(cx.listener(Self::key))
            .capture_action(cx.listener(|t, _: &gpui_component::input::Copy, window, cx| {
                if t.data(cx).input.is_none() && t.table.focus_handle(cx).is_focused(window) {
                    cx.stop_propagation();
                    t.copy_as(CopyAs::Text, false, window, cx);
                }
            }))
            .when_some(self.find.clone(), |d, (f, r)| {
                d.child(
                    h_flex()
                        .p_1()
                        .gap_2()
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .child(div().w(px(240.)).child(Input::new(&f).small()))
                        .child(Button::new("next").small().label(tr("Suivant", "Next")).on_click(cx.listener(|t, _, w, cx| t.find_next(w, cx))))
                        .when_some(r, |d, r| d.child(div().w(px(240.)).child(Input::new(&r).small())).child(Button::new("replace").small().label(tr("Tout remplacer", "Replace all")).on_click(cx.listener(|t, _, w, cx| t.replace_all(w, cx)))))
                        .child(div().flex_1())
                        .child(icon_btn("x", I::X, tr("Fermer", "Close")).on_click(cx.listener(|t, _, _, cx| {
                            t.find = None;
                            cx.notify();
                        }))),
                )
            })
            .child(div().flex_1().min_h_0().child(DataTable::new(&self.table).xsmall().stripe(true).bordered(false).when(filters, |t| t.header_row_height(px(54.)))))
    }
}

// ------------------------------------------------ contenu long (DON-08)

/// Affiche une cellule en texte, JSON, XML, hexadécimal ou image ; la saisie revient dans la grille.
pub fn view_cell(grid: &Entity<Grid>, row: usize, col: usize, window: &mut Window, cx: &mut App) {
    let g = grid.read(cx);
    let d = g.data(cx);
    let cell = match d.shown_value(row, col) {
        Some(Val::Set(v)) => v,
        _ => Cell::Null,
    };
    let Some(c) = d.columns.get(col).cloned() else { return };
    let can = d.editable() && d.col_def(col).is_some_and(|c| c.generated.is_none());
    let grid = can.then(|| grid.clone());
    let view = cx.new(|cx| Viewer::new(c.clone(), cell, row, col, grid, window, cx));
    let title: Str = format!("{} · {}", c.name, c.type_name).into();
    dialog(window, cx, move |d, window, _| d.title(title.clone()).w((window.viewport_size().width * 0.8).min(px(1000.))).child(view.clone()));
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    Text,
    Json,
    Xml,
    Hex,
    Image,
}

struct Viewer {
    cell: Cell,
    at: (usize, usize),
    mode: Mode,
    modes: Vec<Mode>,
    editor: Entity<EditorState>,
    image: Option<Arc<gpui::Image>>,
    grid: Option<Entity<Grid>>,
}

impl Viewer {
    fn new(c: Column, cell: Cell, row: usize, col: usize, grid: Option<Entity<Grid>>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let s = cell.str();
        let mut modes = vec![Mode::Text];
        let t = s.trim_start();
        if matches!(cell, Cell::Json(_)) || c.kind == Kind::Json || ((t.starts_with('{') || t.starts_with('[')) && serde_json::from_str::<serde_json::Value>(t).is_ok()) {
            modes.insert(0, Mode::Json);
        }
        if c.kind == Kind::Xml || t.starts_with("<?xml") {
            modes.insert(0, Mode::Xml);
        }
        let mut image = None;
        if let Cell::Bytes(b) = &cell {
            modes = vec![Mode::Hex, Mode::Text];
            if let Some(f) = rustquery_core::grid::image_format(b) {
                use gpui::ImageFormat as F;
                let f = match f {
                    "png" => F::Png,
                    "jpeg" => F::Jpeg,
                    "gif" => F::Gif,
                    "bmp" => F::Bmp,
                    _ => F::Webp,
                };
                image = Some(Arc::new(gpui::Image::from_bytes(f, b.clone())));
                modes.insert(0, Mode::Image);
            }
        } else {
            modes.push(Mode::Hex);
        }
        let editor = cx.new(|cx| EditorState::new(window, cx).soft_wrap(true));
        let mut v = Viewer { cell, at: (row, col), mode: modes[0], modes, editor, image, grid };
        v.show(window, cx);
        v
    }
    fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let s = match (self.mode, &self.cell) {
            (Mode::Hex, Cell::Bytes(b)) => rustquery_core::grid::hex_dump(b),
            (Mode::Hex, c) => rustquery_core::grid::hex_dump(c.str().as_bytes()),
            (Mode::Text, Cell::Bytes(b)) => String::from_utf8_lossy(b).into_owned(),
            (Mode::Json, Cell::Json(v)) => serde_json::to_string_pretty(v).unwrap_or_default(),
            (Mode::Json, c) => serde_json::from_str::<serde_json::Value>(&c.str()).ok().and_then(|v| serde_json::to_string_pretty(&v).ok()).unwrap_or(c.str()),
            (Mode::Xml, c) => rustquery_core::grid::pretty_xml(&c.str()),
            (_, c) => c.str(),
        };
        self.editor.update(cx, |e, cx| e.set_value(s, window, cx));
        cx.notify();
    }
    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(g) = self.grid.clone() else { return };
        let s = self.editor.read(cx).value().to_string();
        let v = if self.mode == Mode::Hex {
            match rustquery_core::grid::parse_hex(&s) {
                Ok(b) if matches!(self.cell, Cell::Bytes(_)) => Cell::Bytes(b),
                Ok(b) => Cell::Text(String::from_utf8_lossy(&b).into_owned()),
                Err(e) => return show_error(tr("Contenu hexadécimal", "Hexadecimal content"), &e, window, cx),
            }
        } else {
            let d = g.read(cx).data(cx);
            match d.col_def(self.at.1) {
                Some(c) => rustquery_core::grid::parse_input(d.engine, c, &s),
                None => Cell::Text(s),
            }
        };
        let (r, c) = self.at;
        g.update(cx, |g, cx| g.put(r, c, Val::Set(v), cx));
        window.close_dialog(cx);
    }
}

impl Render for Viewer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let size = match &self.cell {
            Cell::Bytes(b) => b.len(),
            c => c.str().len(),
        };
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_1()
                    .children(self.modes.clone().into_iter().map(|m| {
                        let l = match m {
                            Mode::Text => tr("Texte", "Text"),
                            Mode::Json => "JSON",
                            Mode::Xml => "XML",
                            Mode::Hex => tr("Hexadécimal", "Hex"),
                            Mode::Image => "Image",
                        };
                        Button::new(l).small().label(l).selected(self.mode == m).on_click(cx.listener(move |t, _, w, cx| {
                            t.mode = m;
                            t.show(w, cx);
                        }))
                    }))
                    .child(div().flex_1())
                    .child(note(format!("{} {}", count(size as u64), tr("octets", "bytes")), cx)),
            )
            .child(match (&self.image, self.mode) {
                (Some(i), Mode::Image) => div().h(px(460.)).flex().items_center().justify_center().child(gpui::img(i.clone()).max_h(px(450.)).max_w_full()).into_any_element(),
                _ => div().h(px(460.)).border_1().border_color(cx.theme().border).font_family(cx.theme().mono_font_family.clone()).child(Editor::new(&self.editor).h(px(456.)).bordered(false)).into_any_element(),
            })
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("copy").small().ghost().label(tr("Copier", "Copy")).on_click(cx.listener(|t, _, _, cx| copy_text(t.editor.read(cx).value().to_string(), cx))))
                    .child(Button::new("close").small().label(tr("Fermer", "Close")).on_click(|_, w, cx| w.close_dialog(cx)))
                    .when(self.grid.is_some() && self.mode != Mode::Image, |d| d.child(Button::new("ok").small().primary().label(tr("Garder la modification", "Keep change")).on_click(cx.listener(|t, _, w, cx| t.save(w, cx))))),
            )
    }
}
