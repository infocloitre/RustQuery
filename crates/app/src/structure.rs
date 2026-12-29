//! Structure d'une table et concepteur (STR-01, STR-02) ; code des objets (STR-03).

use crate::cmd::Cmd;
use crate::prelude::*;
use crate::query::Code;
use crate::workspace::open_page;
use rustquery_core::design;

/// Ouvre le code d'un objet dans un onglet de requête, prêt à être modifié.
pub fn code(conn: &str, db: &str, o: DbObject, window: &mut Window, cx: &mut App) {
    let (c, d) = (conn.to_string(), db.to_string());
    with_session(conn, window, cx, move |s, window, cx| {
        let (d2, o2) = (d.clone(), o.clone());
        let e = s.engine();
        bg_app(window, cx, async move { s.ddl(&d2, &o2).await }, move |r, window, cx| match r {
            Ok(src) => {
                let src = if o.kind.is_code() && e.is_sql() { design::editable(e, &o, &src) } else { src };
                if let Some(p) = crate::query::open(&c, &d, &o.schema, &src, false, window, cx) {
                    p.update(cx, |p, _| p.named(&o.name, &src));
                }
            }
            Err(e) => show_error(&o.name, &e, window, cx),
        });
    });
}

/// Nouvel objet : concepteur pour une table, modèle de code pour le reste.
pub fn create(conn: &str, db: &str, schema: &str, kind: ObjectKind, window: &mut Window, cx: &mut App) {
    let Some(c) = core(cx).conn(conn) else { return };
    let e = c.engine;
    let schema = if schema.is_empty() { e.default_schema() } else { schema }.to_string();
    if kind == ObjectKind::Table {
        let id = ColumnDef { name: "id".into(), type_name: types(e)[0].into(), auto_increment: true, ..Default::default() };
        let def = TableDef { schema: schema.clone(), name: tr("nouvelle_table", "new_table").into(), columns: vec![id], primary_key: vec!["id".into()], ..Default::default() };
        return open_model(conn, db, def, true, None, window, cx);
    }
    crate::query::open(conn, db, &schema, &design::template(e, kind, &schema), false, window, cx);
}

/// Concepteur sur une définition donnée ; `save` la rend à un modèle au lieu de l'écrire en base.
pub type SaveTo = std::rc::Rc<dyn Fn(TableDef, &mut Window, &mut App)>;
pub fn open_model(conn: &str, db: &str, def: TableDef, fresh: bool, save: Option<SaveTo>, window: &mut Window, cx: &mut App) {
    let (c, t) = (conn.to_string(), TableRef::new(db, &def.schema, &def.name));
    let p = cx.new(|cx| {
        let mut p = StructurePage::new(c, t, ObjectKind::Table, window, cx);
        p.fresh = fresh;
        p.save = save;
        p.old = Some(def.clone());
        p.begin(def, window, cx);
        p
    });
    open_page(p, window, cx);
}

pub fn open(conn: &str, t: &TableRef, kind: ObjectKind, window: &mut Window, cx: &mut App) {
    let (c, t) = (conn.to_string(), t.clone());
    let p = cx.new(|cx| {
        let mut p = StructurePage::new(c, t, kind, window, cx);
        p.load(window, cx);
        p
    });
    open_page(p, window, cx);
}

pub fn types(e: Engine) -> &'static [&'static str] {
    match e {
        Engine::Postgres => &["integer", "bigint", "smallint", "numeric(12,2)", "double precision", "boolean", "text", "varchar(100)", "date", "timestamp", "timestamptz", "time", "uuid", "jsonb", "bytea", "text[]", "inet"],
        Engine::MySql => &["int", "bigint", "smallint", "tinyint(1)", "decimal(12,2)", "double", "varchar(100)", "text", "longtext", "date", "datetime", "timestamp", "time", "json", "blob", "enum('a','b')", "bit(1)", "char(36)"],
        Engine::SqlServer => &["int", "bigint", "smallint", "bit", "decimal(12,2)", "float", "nvarchar(100)", "nvarchar(max)", "varchar(100)", "date", "datetime2", "datetimeoffset", "time", "uniqueidentifier", "varbinary(max)", "xml", "money"],
        Engine::Mongo => &["string"],
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Pane {
    Columns,
    Indexes,
    Keys,
    Checks,
    Triggers,
    Ddl,
}

struct ColIn {
    /// Nom d'origine, pour distinguer un renommage d'un remplacement.
    was: Option<String>,
    def: ColumnDef,
    pk: bool,
    name: Entity<InputState>,
    ty: Entity<InputState>,
    default: Entity<InputState>,
    comment: Entity<InputState>,
}
struct IdxIn {
    def: IndexDef,
    name: Entity<InputState>,
    cols: Entity<InputState>,
}
struct FkIn {
    def: ForeignKey,
    name: Entity<InputState>,
    cols: Entity<InputState>,
    table: Entity<InputState>,
    rcols: Entity<InputState>,
}
struct CkIn {
    name: Entity<InputState>,
    expr: Entity<InputState>,
}
struct Form {
    name: Entity<InputState>,
    comment: Entity<InputState>,
    cols: Vec<ColIn>,
    idx: Vec<IdxIn>,
    fks: Vec<FkIn>,
    cks: Vec<CkIn>,
}

pub struct StructurePage {
    conn: String,
    t: TableRef,
    kind: ObjectKind,
    old: Option<TableDef>,
    fresh: bool,
    save: Option<SaveTo>,
    form: Option<Form>,
    pane: Pane,
    ddl: Entity<Code>,
    error: Option<Error>,
    loading: bool,
}

fn list(s: &str) -> Vec<String> {
    s.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
}
const ACTIONS: [&str; 5] = ["", "CASCADE", "SET NULL", "SET DEFAULT", "RESTRICT"];

impl StructurePage {
    fn new(conn: String, t: TableRef, kind: ObjectKind, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let e = core(cx).conn(&conn).map(|c| c.engine).unwrap_or_default();
        let ddl = cx.new(|cx| Code::new(e, &conn, "", window, cx).locked());
        StructurePage { conn, t, kind, old: None, fresh: false, save: None, form: None, pane: Pane::Columns, ddl, error: None, loading: false }
    }
    fn engine(&self, cx: &App) -> Engine {
        core(cx).conn(&self.conn).map(|c| c.engine).unwrap_or(self.ddl.read(cx).engine)
    }
    fn can_edit(&self, cx: &App) -> bool {
        self.save.is_some() || (self.kind == ObjectKind::Table && self.engine(cx).is_sql() && core(cx).conn(&self.conn).is_some_and(|c| !c.read_only))
    }

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.loading = true;
        self.error = None;
        let this = cx.entity();
        let id = self.conn.clone();
        window.defer(cx, move |w, cx| {
            with_session(&id, w, cx, move |s, w, cx| {
                this.update(cx, |t, cx| {
                    let (r, k) = (t.t.clone(), t.kind);
                    bg(
                        w,
                        cx,
                        async move {
                            let d = s.table(&r).await?;
                            let src = s.ddl(&r.db, &DbObject::new(k, &r.schema, &r.name)).await.unwrap_or_else(|e| format!("-- {}", e.full()));
                            Ok::<_, Error>((d, src))
                        },
                        |t: &mut Self, r, w, cx| {
                            t.loading = false;
                            match r {
                                Ok((d, src)) => {
                                    t.old = Some(d);
                                    t.form = None;
                                    t.ddl.update(cx, |c, cx| c.set_text(&src, w, cx));
                                }
                                Err(e) => t.error = Some(e),
                            }
                        },
                    );
                })
            })
        });
        cx.notify();
    }

    fn column(c: &ColumnDef, pk: bool, was: bool, window: &mut Window, cx: &mut App) -> ColIn {
        ColIn {
            was: was.then(|| c.name.clone()),
            pk,
            name: text(c.name.clone(), tr("nom", "name"), window, cx),
            ty: text(c.type_name.clone(), "type", window, cx),
            default: text(c.default.clone().unwrap_or_default(), "", window, cx),
            comment: text(c.comment.clone(), "", window, cx),
            def: c.clone(),
        }
    }
    fn index(i: &IndexDef, window: &mut Window, cx: &mut App) -> IdxIn {
        IdxIn { name: text(i.name.clone(), tr("nom", "name"), window, cx), cols: text(i.columns.join(", "), "col1, col2", window, cx), def: i.clone() }
    }
    fn fk(f: &ForeignKey, window: &mut Window, cx: &mut App) -> FkIn {
        let t = if f.ref_schema.is_empty() { f.ref_table.clone() } else { format!("{}.{}", f.ref_schema, f.ref_table) };
        FkIn { name: text(f.name.clone(), tr("nom", "name"), window, cx), cols: text(f.columns.join(", "), "col", window, cx), table: text(t, "table", window, cx), rcols: text(f.ref_columns.join(", "), "id", window, cx), def: f.clone() }
    }

    fn begin(&mut self, d: TableDef, window: &mut Window, cx: &mut Context<Self>) {
        let was = !self.fresh;
        self.form = Some(Form {
            name: text(d.name.clone(), tr("nom de la table", "table name"), window, cx),
            comment: text(d.comment.clone(), tr("commentaire", "comment"), window, cx),
            cols: d.columns.iter().map(|c| Self::column(c, d.primary_key.contains(&c.name), was, window, cx)).collect(),
            idx: d.indexes.iter().map(|i| Self::index(i, window, cx)).collect(),
            fks: d.foreign_keys.iter().map(|f| Self::fk(f, window, cx)).collect(),
            cks: d.checks.iter().map(|c| CkIn { name: text(c.name.clone(), tr("nom", "name"), window, cx), expr: text(c.expr.clone(), "prix > 0", window, cx) }).collect(),
        });
        if self.pane == Pane::Ddl {
            self.pane = Pane::Columns;
        }
        cx.notify();
    }

    /// Définition décrite par le formulaire, et colonnes renommées.
    fn wanted(&self, cx: &App) -> Option<(TableDef, Vec<(String, String)>)> {
        let f = self.form.as_ref()?;
        let old = self.old.clone().unwrap_or_default();
        let mut d = TableDef { name: val(&f.name, cx).trim().into(), comment: val(&f.comment, cx), triggers: old.triggers.clone(), ..old.clone() };
        let mut ren = vec![];
        d.columns.clear();
        let mut pk: Vec<String> = vec![];
        for c in &f.cols {
            let n = val(&c.name, cx).trim().to_string();
            if n.is_empty() {
                continue;
            }
            if let Some(w) = c.was.as_ref().filter(|w| **w != n) {
                ren.push((w.clone(), n.clone()));
            }
            if c.pk {
                pk.push(n.clone());
            }
            let df = val(&c.default, cx);
            d.columns.push(ColumnDef { name: n, type_name: val(&c.ty, cx).trim().into(), default: (!df.trim().is_empty()).then(|| df.trim().to_string()), comment: val(&c.comment, cx), nullable: c.def.nullable && !c.pk, ..c.def.clone() });
        }
        // L'ordre d'une clé primaire inchangée est gardé.
        let now = |n: &String| ren.iter().find(|r| &r.0 == n).map(|r| r.1.clone()).unwrap_or(n.clone());
        let before: Vec<String> = old.primary_key.iter().map(now).collect();
        let (mut a, mut b) = (before.clone(), pk.clone());
        a.sort();
        b.sort();
        d.primary_key = if a == b { before } else { pk };
        d.indexes = f
            .idx
            .iter()
            .filter_map(|i| {
                let (n, c) = (val(&i.name, cx).trim().to_string(), list(&val(&i.cols, cx)));
                let same = n == i.def.name && c == i.def.columns;
                (!n.is_empty() && !c.is_empty()).then(|| IndexDef { name: n, columns: c, definition: i.def.definition.clone().filter(|_| same), ..i.def.clone() })
            })
            .collect();
        d.foreign_keys = f
            .fks
            .iter()
            .filter_map(|k| {
                let t = val(&k.table, cx);
                let (s, t) = t.trim().split_once('.').unwrap_or(("", t.trim()));
                let c = list(&val(&k.cols, cx));
                (!t.is_empty() && !c.is_empty()).then(|| ForeignKey { name: val(&k.name, cx).trim().into(), columns: c, ref_schema: if s.is_empty() { k.def.ref_schema.clone() } else { s.into() }, ref_table: t.into(), ref_columns: list(&val(&k.rcols, cx)), ..k.def.clone() })
            })
            .collect();
        d.checks = f.cks.iter().map(|c| CheckDef { name: val(&c.name, cx).trim().into(), expr: val(&c.expr, cx).trim().into() }).filter(|c| !c.expr.is_empty()).collect();
        Some((d, ren))
    }

    fn script(&self, cx: &App) -> Vec<String> {
        let Some((d, ren)) = self.wanted(cx) else { return vec![] };
        let e = self.engine(cx);
        match (&self.old, self.fresh) {
            (Some(o), false) => design::alter_table(e, o, &d, &ren),
            _ => design::create_table(e, &d),
        }
    }

    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((d, _)) = self.wanted(cx) else { return };
        if d.name.is_empty() || d.columns.is_empty() || d.columns.iter().any(|c| c.type_name.is_empty() && c.generated.is_none()) {
            return warn(tr("Donnez un nom à la table et un type à chaque colonne", "Give the table a name and every column a type"), window, cx);
        }
        if let Some(s) = self.save.clone() {
            self.old = Some(d.clone());
            window.defer(cx, move |w, cx| s(d, w, cx));
            return toast(tr("Modèle mis à jour", "Model updated"), window, cx);
        }
        let (c, db, stmts) = (self.conn.clone(), self.t.db.clone(), self.script(cx));
        let this = cx.entity();
        let name = d.name;
        crate::tools::apply_script(tr("Structure de la table", "Table structure"), &c, &db, stmts, window, cx, move |w, cx| {
            let n = name.clone();
            this.update(cx, |t, cx| {
                t.t.name = n;
                t.fresh = false;
                t.load(w, cx);
            })
        });
    }

    fn columns(&self, cx: &Context<Self>) -> AnyElement {
        let e = self.engine(cx);
        let mongo = e == Engine::Mongo;
        let w = [180., 170., 60., 60., 60., 170., 200.];
        let heads = if mongo { [tr("Champ", "Field"), "Type", "", tr("Clé", "Key"), "", "", ""] } else { [tr("Colonne", "Column"), "Type", "NULL", tr("Clé", "Key"), "Auto", tr("Par défaut", "Default"), tr("Commentaire", "Comment")] };
        let head = h_flex().h(px(28.)).px_2().gap_2().text_sm().font_semibold().text_color(cx.theme().muted_foreground).border_b_1().border_color(cx.theme().border).children(heads.iter().zip(w).map(|(h, w)| div().w(px(w)).flex_shrink_0().child(h.to_string())));
        let body: Vec<AnyElement> = match &self.form {
            None => self
                .old
                .iter()
                .flat_map(|d| d.columns.iter().map(move |c| (d, c)))
                .map(|(d, c)| {
                    let yes = |b: bool| if b { "✓" } else { "" }.to_string();
                    let fk = d.foreign_keys.iter().any(|f| f.columns.contains(&c.name));
                    let key = [d.primary_key.contains(&c.name).then_some("PK"), fk.then_some("FK")].into_iter().flatten().collect::<Vec<_>>().join(" ");
                    let df = c.generated.as_ref().map(|g| format!("= {g}")).or(c.default.clone()).unwrap_or_default();
                    let cells = [c.name.clone(), c.type_name.clone(), if mongo { String::new() } else { yes(c.nullable) }, key, yes(c.auto_increment), df, c.comment.clone()];
                    h_flex().h(px(28.)).px_2().gap_2().text_sm().hover(|d| d.bg(cx.theme().list_hover)).children(cells.into_iter().zip(w).enumerate().map(|(i, (s, w))| div().w(px(w)).flex_shrink_0().truncate().when(i == 0, |d| d.font_semibold()).child(s))).into_any_element()
                })
                .collect(),
            Some(f) => f
                .cols
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    let ty = c.ty.clone();
                    let gen = c.def.generated.is_some();
                    let check = |id: &'static str, on: bool, f: fn(&mut ColIn)| {
                        div().w(px(60.)).flex_shrink_0().child(Checkbox::new((id, i)).checked(on).on_click(cx.listener(move |t, _: &bool, _, cx| {
                            if let Some(x) = t.form.as_mut().and_then(|f2| f2.cols.get_mut(i)) {
                                f(x);
                            }
                            cx.notify();
                        })))
                    };
                    let mv = |a: usize, b: usize| {
                        cx.listener(move |t: &mut Self, _: &ClickEvent, _, cx| {
                            if let Some(f) = t.form.as_mut() {
                                if b < f.cols.len() {
                                    f.cols.swap(a, b);
                                }
                            }
                            cx.notify();
                        })
                    };
                    h_flex()
                        .px_2()
                        .py_0p5()
                        .gap_2()
                        .child(div().w(px(w[0])).flex_shrink_0().child(Input::new(&c.name).small()))
                        .child(h_flex().w(px(w[1])).flex_shrink_0().child(div().flex_1().child(Input::new(&c.ty).small().disabled(gen))).child(Button::new(("ty", i)).xsmall().ghost().icon(Icon::new(I::ChevronDown)).dropdown_menu(move |m, _, _| {
                            types(e).iter().fold(m.scrollable(true).max_h(px(320.)), |m, t| {
                                let ty = ty.clone();
                                m.item(PopupMenuItem::new(*t).on_click(move |_, w, cx| set_val(&ty, *t, w, cx)))
                            })
                        })))
                        .child(check("null", c.def.nullable && !c.pk, |c| c.def.nullable = !c.def.nullable))
                        .child(check("pk", c.pk, |c| c.pk = !c.pk))
                        .child(check("auto", c.def.auto_increment, |c| c.def.auto_increment = !c.def.auto_increment))
                        .child(div().w(px(w[5])).flex_shrink_0().child(Input::new(&c.default).small().disabled(gen)))
                        .child(div().w(px(w[6])).flex_shrink_0().child(Input::new(&c.comment).small()))
                        // PostgreSQL et SQL Server ne savent pas déplacer une colonne existante.
                        .when(self.fresh || self.save.is_some() || e == Engine::MySql, |d| d.child(Button::new(("cu", i)).xsmall().ghost().icon(Icon::new(I::ArrowUp)).disabled(i == 0).on_click(mv(i, i.wrapping_sub(1)))).child(Button::new(("cd", i)).xsmall().ghost().icon(Icon::new(I::ArrowDown)).on_click(mv(i, i + 1))))
                        .child(Button::new(("cx", i)).xsmall().ghost().icon(Icon::new(I::X)).on_click(cx.listener(move |t, _, _, cx| {
                            if let Some(f) = t.form.as_mut() {
                                f.cols.remove(i);
                            }
                            cx.notify();
                        })))
                        .into_any_element()
                })
                .collect(),
        };
        v_flex()
            .child(head)
            .children(body)
            .when(self.form.is_some(), |d| {
                d.child(h_flex().p_2().child(Button::new("+c").small().ghost().label(tr("+ Colonne", "+ Column")).on_click(cx.listener(|t, _, w, cx| {
                    let e = t.engine(cx);
                    let c = Self::column(&ColumnDef { type_name: types(e)[types(e).iter().position(|t| t.contains("char")).unwrap_or(0)].into(), nullable: true, ..Default::default() }, false, false, w, cx);
                    c.name.update(cx, |i, cx| i.focus(w, cx));
                    if let Some(f) = t.form.as_mut() {
                        f.cols.push(c);
                    }
                    cx.notify();
                }))))
            })
            .into_any_element()
    }

    fn row(cells: Vec<(f32, String)>, cx: &App) -> gpui::Div {
        h_flex().min_h(px(28.)).px_2().gap_2().text_sm().border_b_1().border_color(cx.theme().border.opacity(0.5)).children(cells.into_iter().map(|(w, s)| div().w(px(w)).flex_shrink_0().truncate().child(s)))
    }

    fn others(&self, cx: &Context<Self>) -> AnyElement {
        let none = |s: &str| div().p_3().child(note(s.to_string(), cx)).into_any_element();
        let Some(d) = &self.old else { return div().into_any_element() };
        let f = self.form.as_ref();
        let add = |label: &'static str, g: fn(&mut Form, &mut Window, &mut App)| {
            div().p_2().child(Button::new("+").small().ghost().label(label).on_click(cx.listener(move |t, _, w, cx| {
                if let Some(f) = t.form.as_mut() {
                    g(f, w, cx);
                }
                cx.notify();
            })))
        };
        let del = |i: usize, g: fn(&mut Form, usize)| {
            Button::new(("del", i)).xsmall().ghost().icon(Icon::new(I::X)).on_click(cx.listener(move |t, _, _, cx| {
                if let Some(f) = t.form.as_mut() {
                    g(f, i);
                }
                cx.notify();
            }))
        };
        let small = |w: f32, i: &Entity<InputState>| div().w(px(w)).flex_shrink_0().child(Input::new(i).small());
        match self.pane {
            Pane::Indexes => match f {
                Some(f) => v_flex()
                    .children(f.idx.iter().enumerate().map(|(i, x)| {
                        h_flex().px_2().py_0p5().gap_2().child(small(220., &x.name)).child(small(280., &x.cols)).child(Checkbox::new(("un", i)).small().label("Unique").checked(x.def.unique).on_click(cx.listener(move |t, v: &bool, _, cx| {
                            if let Some(f) = t.form.as_mut() {
                                f.idx[i].def.unique = *v;
                                f.idx[i].def.definition = None;
                            }
                            cx.notify();
                        }))).child(note(x.def.method.clone(), cx)).child(del(i, |f, i| drop(f.idx.remove(i))))
                    }))
                    .child(add(tr("+ Index", "+ Index"), |f, w, cx| f.idx.push(Self::index(&IndexDef::default(), w, cx))))
                    .into_any_element(),
                None if d.indexes.is_empty() => none(tr("Aucun index", "No index")),
                None => v_flex().children(d.indexes.iter().map(|i| Self::row(vec![(260., i.name.clone()), (260., i.columns.join(", ")), (80., if i.unique { "unique".into() } else { String::new() }), (90., i.method.clone()), (500., i.definition.clone().unwrap_or_default())], cx))).into_any_element(),
            },
            Pane::Keys => match f {
                Some(f) => v_flex()
                    .children(f.fks.iter().enumerate().map(|(i, x)| {
                        let act = |id: &'static str, now: &str, g: fn(&mut ForeignKey) -> &mut String| {
                            let this = cx.entity();
                            let show = |s: &str| Str::from(if s.is_empty() { "NO ACTION".to_string() } else { s.into() });
                            choice((id, i), show(now), ACTIONS.iter().map(|a| (show(a), *a)).collect(), move |a, _, cx| {
                                this.update(cx, |t, cx| {
                                    if let Some(f) = t.form.as_mut() {
                                        *g(&mut f.fks[i].def) = a.into();
                                    }
                                    cx.notify();
                                })
                            })
                        };
                        h_flex()
                            .px_2()
                            .py_0p5()
                            .gap_2()
                            .text_sm()
                            .child(small(180., &x.name))
                            .child(small(140., &x.cols))
                            .child("→")
                            .child(small(170., &x.table))
                            .child(small(120., &x.rcols))
                            .child("ON DELETE")
                            .child(act("od", &x.def.on_delete, |f| &mut f.on_delete))
                            .child("ON UPDATE")
                            .child(act("ou", &x.def.on_update, |f| &mut f.on_update))
                            .child(del(i, |f, i| drop(f.fks.remove(i))))
                    }))
                    .child(add(tr("+ Clé étrangère", "+ Foreign key"), |f, w, cx| f.fks.push(Self::fk(&ForeignKey::default(), w, cx))))
                    .into_any_element(),
                None => v_flex()
                    .when(!d.primary_key.is_empty(), |v| v.child(Self::row(vec![(260., format!("PRIMARY KEY {}", d.pk_name)), (400., d.primary_key.join(", "))], cx)))
                    .children(d.foreign_keys.iter().map(|k| Self::row(vec![(260., k.name.clone()), (200., k.columns.join(", ")), (300., format!("→ {}.{} ({})", k.ref_schema, k.ref_table, k.ref_columns.join(", "))), (260., format!("ON DELETE {} · ON UPDATE {}", if k.on_delete.is_empty() { "NO ACTION" } else { &k.on_delete }, if k.on_update.is_empty() { "NO ACTION" } else { &k.on_update }))], cx)))
                    .into_any_element(),
            },
            Pane::Checks => match f {
                Some(f) => v_flex()
                    .children(f.cks.iter().enumerate().map(|(i, x)| h_flex().px_2().py_0p5().gap_2().child(small(220., &x.name)).child(small(500., &x.expr)).child(del(i, |f, i| drop(f.cks.remove(i))))))
                    .child(add(tr("+ Contrainte", "+ Check"), |f, w, cx| f.cks.push(CkIn { name: text("", tr("nom", "name"), w, cx), expr: text("", "prix > 0", w, cx) })))
                    .into_any_element(),
                None if d.checks.is_empty() => none(tr("Aucune contrainte", "No check constraint")),
                None => v_flex().children(d.checks.iter().map(|c| Self::row(vec![(260., c.name.clone()), (800., c.expr.clone())], cx))).into_any_element(),
            },
            Pane::Triggers if d.triggers.is_empty() => none(tr("Aucun déclencheur", "No trigger")),
            Pane::Triggers => v_flex()
                .p_3()
                .gap_3()
                .children(d.triggers.iter().map(|t| v_flex().gap_1().child(div().font_semibold().child(t.name.clone())).child(div().p_2().rounded(cx.theme().radius).bg(cx.theme().muted).text_sm().whitespace_normal().font_family(cx.theme().mono_font_family.clone()).child(t.ddl.clone()))))
                .into_any_element(),
            _ => div().into_any_element(),
        }
    }
}

impl Page for StructurePage {
    fn title(&self, _: &App) -> Str {
        format!("{} · {}", self.t.name, tr("structure", "structure")).into()
    }
    fn icon(&self) -> I {
        I::TableProperties
    }
    fn conn(&self) -> Option<String> {
        Some(self.conn.clone())
    }
    fn place(&self, _: &App) -> (String, String) {
        (self.t.db.clone(), self.t.schema.clone())
    }
    fn key(&self) -> String {
        if self.fresh || self.save.is_some() { String::new() } else { format!("struct:{}:{}:{}:{}", self.conn, self.t.db, self.t.schema, self.t.name) }
    }
    fn dirty(&self, cx: &App) -> bool {
        self.form.is_some() && (self.fresh || self.save.is_none() && !self.script(cx).is_empty())
    }
    fn on(&mut self, c: Cmd, window: &mut Window, cx: &mut Context<Self>) {
        match c {
            Cmd::Refresh if !self.fresh && self.save.is_none() => self.load(window, cx),
            Cmd::Apply | Cmd::Save if self.form.is_some() => self.apply(window, cx),
            _ => {}
        }
    }
}

impl Render for StructurePage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let e = self.engine(cx);
        let editing = self.form.is_some();
        let d = self.old.clone().unwrap_or_default();
        let tab = |p: Pane, l: String| Button::new(Str::from(l.clone())).small().ghost().label(l).selected(self.pane == p).on_click(cx.listener(move |t, _, w, cx| {
            t.pane = p;
            if p == Pane::Ddl && t.form.is_some() {
                let s = rustquery_core::sync::text(t.engine(cx), &t.script(cx));
                let s = if s.trim().is_empty() { tr("-- Aucun changement", "-- No change").to_string() } else { s };
                t.ddl.update(cx, |c, cx| c.set_text(&s, w, cx));
            }
            cx.notify();
        }));
        let _ = window;
        let (n1, n2, n3) = match &self.form {
            Some(f) => (f.idx.len(), f.fks.len(), f.cks.len()),
            None => (d.indexes.len(), d.foreign_keys.len() + !d.primary_key.is_empty() as usize, d.checks.len()),
        };
        let head = bar(cx)
            .child(tab(Pane::Columns, format!("{} ({})", if e == Engine::Mongo { tr("Champs", "Fields") } else { tr("Colonnes", "Columns") }, self.form.as_ref().map_or(d.columns.len(), |f| f.cols.len()))))
            .child(tab(Pane::Indexes, format!("Index ({n1})")))
            .when(e.is_sql(), |b| b.child(tab(Pane::Keys, format!("{} ({n2})", tr("Clés", "Keys")))).child(tab(Pane::Checks, format!("{} ({n3})", tr("Contraintes", "Checks")))).child(tab(Pane::Triggers, format!("{} ({})", tr("Déclencheurs", "Triggers"), d.triggers.len()))))
            .child(tab(Pane::Ddl, if editing { tr("Aperçu SQL", "SQL preview").into() } else if e == Engine::Mongo { tr("Validation et DDL", "Validation and DDL").into() } else { "DDL".to_string() }))
            .child(div().flex_1())
            .when_some(self.form.as_ref(), |b, f| b.child(div().w(px(200.)).child(Input::new(&f.name).small())).child(div().w(px(200.)).child(Input::new(&f.comment).small())))
            .when(e == Engine::Mongo && self.can_index(cx), |b| {
                let (c, t) = (self.conn.clone(), self.t.clone());
                b.child(Button::new("mi").small().outline().label(tr("Nouvel index…", "New index…")).on_click(move |_, w, cx| {
                    let q = format!("db.getCollection({}).createIndex({{ champ: 1 }}, {{ unique: false }})", serde_json::Value::String(t.name.clone()));
                    crate::query::open(&c, &t.db, "", &q, false, w, cx);
                }))
            })
            .when(!editing && self.can_edit(cx) && self.old.is_some(), |b| {
                b.child(Button::new("edit").small().primary().icon(Icon::new(I::Pencil)).label(tr("Modifier", "Edit")).on_click(cx.listener(|t, _, w, cx| {
                    if let Some(d) = t.old.clone() {
                        t.begin(d, w, cx);
                    }
                })))
            })
            .when(editing, |b| {
                b.when(!self.fresh && self.save.is_none(), |b| {
                    b.child(Button::new("no").small().label(tr("Abandonner", "Discard")).on_click(cx.listener(|t, _, w, cx| t.load(w, cx))))
                })
                .child(Button::new("ok").small().primary().label(if self.save.is_some() { tr("Enregistrer dans le modèle", "Save to model") } else if self.fresh { tr("Créer…", "Create…") } else { tr("Appliquer…", "Apply…") }).on_click(cx.listener(|t, _, w, cx| t.apply(w, cx))))
            });
        let body = match self.pane {
            Pane::Ddl => self.ddl.clone().into_any_element(),
            Pane::Columns => div().id("cols").size_full().overflow_scroll().child(self.columns(cx)).into_any_element(),
            _ => div().id("oth").size_full().overflow_scroll().child(self.others(cx)).into_any_element(),
        };
        v_flex().size_full().child(head).when(self.loading, |v| v.child(h_flex().p_3().gap_2().child(Spinner::new().small()).child(tr("Lecture…", "Reading…")))).when_some(self.error.as_ref(), |v, e| v.child(banner(e.full(), true, cx))).child(div().flex_1().min_h_0().child(body))
    }
}

impl StructurePage {
    fn can_index(&self, cx: &App) -> bool {
        core(cx).conn(&self.conn).is_some_and(|c| !c.read_only)
    }
}
