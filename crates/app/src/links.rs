//! Lignes des autres tables qui désignent une ligne donnée, par leurs clés étrangères (DON-09).

use crate::prelude::*;

/// Une clé étrangère qui vise la ligne, et le filtre qui montre ses lignes.
struct Link {
    t: TableRef,
    /// Colonnes et valeurs, telles qu'affichées.
    text: String,
    first: Vec<(String, String)>,
}

/// Valeur de la ligne pour une colonne ; `None` si elle est vide ou inconnue.
pub type Values = HashMap<String, String>;

async fn find(s: Arc<Session>, t: TableRef, row: Values) -> Result<Vec<Link>> {
    let e = s.engine();
    let mut schemas = if e.has_schemas() { s.schemas(&t.db).await?.to_vec() } else { vec![String::new()] };
    // Le schéma de la table d'abord : c'est là que sont presque toujours les liens.
    schemas.sort_by_key(|x| *x != t.schema);
    let mut out = vec![];
    for sc in schemas {
        let tables = match s.tables(&t.db, &sc).await {
            Ok(v) => v,
            Err(e) if sc == t.schema => return Err(e),
            // Un schéma sans droit de lecture ne cache pas les autres.
            Err(_) => continue,
        };
        for x in tables.iter() {
            for f in x.foreign_keys.iter().filter(|f| f.ref_table == t.name && (f.ref_schema == t.schema || !e.has_schemas() && f.ref_schema.is_empty())) {
                let pairs: Option<Vec<(&String, &String)>> = f.columns.iter().zip(&f.ref_columns).map(|(a, b)| Some((a, row.get(b)?))).collect();
                if let Some(p) = pairs.filter(|p| !p.is_empty()) {
                    out.push(Link { t: TableRef::new(&t.db, &x.schema, &x.name), text: p.iter().map(|(a, v)| format!("{a} = {v}")).collect::<Vec<_>>().join(", "), first: p.into_iter().map(|(a, v)| (a.clone(), format!("={v}"))).collect() });
                }
            }
        }
    }
    Ok(out)
}

struct Links {
    conn: String,
    schema: String,
    list: Option<Result<Vec<Link>>>,
    picked: HashSet<usize>,
}

/// Cherche les tables liées, puis laisse choisir celles à ouvrir, chacune dans son onglet.
pub fn open(conn: &str, s: Arc<Session>, t: TableRef, row: Values, window: &mut Window, cx: &mut App) {
    let v = cx.new(|cx: &mut Context<Links>| {
        let t2 = t.clone();
        bg(window, cx, find(s, t2, row), |l: &mut Links, r, _, _| l.list = Some(r));
        Links { conn: conn.into(), schema: t.schema.clone(), list: None, picked: HashSet::new() }
    });
    let title: Str = format!("{} {}", tr("Tables liées à", "Tables linked to"), t.name).into();
    dialog(window, cx, move |d, _, _| d.title(title.clone()).w(px(620.)).child(v.clone()));
}

impl Links {
    fn show(&mut self, which: Vec<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Ok(l)) = &self.list else { return };
        let go: Vec<_> = which.iter().filter_map(|i| l.get(*i)).map(|l| (l.t.clone(), l.first.clone())).collect();
        let c = self.conn.clone();
        window.close_dialog(cx);
        window.defer(cx, move |w, cx| {
            for (t, first) in go {
                crate::data::open(&c, t, ObjectKind::Table, first, w, cx);
            }
        });
    }
}

impl Render for Links {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let list = match &self.list {
            None => return h_flex().p_4().gap_2().child(Spinner::new()).child(tr("Lecture des clés étrangères…", "Reading foreign keys…")),
            Some(Err(e)) => return h_flex().child(banner(e.full(), true, cx)),
            Some(Ok(l)) if l.is_empty() => return h_flex().child(note(tr("Aucune clé étrangère ne désigne cette ligne.", "No foreign key points to this row."), cx)),
            Some(Ok(l)) => l,
        };
        let n = list.len();
        let all = self.picked.len() == n;
        let color = crate::colors::object(ObjectKind::Table, cx);
        v_flex()
            .w_full()
            .gap_3()
            .child(note(tr("Cliquez sur une table pour l'ouvrir filtrée sur cette valeur, ou cochez-en plusieurs : chacune s'ouvre dans son onglet.", "Click a table to open it filtered on this value, or tick several: each one opens in its own tab."), cx))
            .child(div().id("links").max_h(px(380.)).overflow_y_scroll().children(list.iter().enumerate().map(|(i, l)| {
                let name = if l.t.schema == self.schema || l.t.schema.is_empty() { l.t.name.clone() } else { format!("{}.{}", l.t.schema, l.t.name) };
                h_flex()
                    .h(px(32.))
                    .px_2()
                    .gap_2()
                    .rounded(cx.theme().radius)
                    .hover(|d| d.bg(cx.theme().list_hover))
                    .child(Checkbox::new(("pick", i)).checked(self.picked.contains(&i)).on_click(cx.listener(move |t, on: &bool, _, cx| {
                        if *on { t.picked.insert(i) } else { t.picked.remove(&i) };
                        cx.notify();
                    })))
                    .child(
                        h_flex()
                            .id(("open", i))
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .gap_2()
                            .cursor_pointer()
                            .child(Icon::new(I::Table).small().text_color(color))
                            .child(div().truncate().font_semibold().child(name))
                            .child(div().flex_1().truncate().text_color(cx.theme().muted_foreground).child(l.text.clone()))
                            .child(Icon::new(I::ArrowUpRight).xsmall().text_color(cx.theme().muted_foreground))
                            .on_click(cx.listener(move |t, _, w, cx| t.show(vec![i], w, cx))),
                    )
            })))
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(Button::new("all").small().ghost().label(if all { tr("Tout décocher", "Untick all") } else { tr("Tout cocher", "Tick all") }).on_click(cx.listener(move |t, _, _, cx| {
                        t.picked = if all { HashSet::new() } else { (0..n).collect() };
                        cx.notify();
                    })))
                    .child(div().flex_1())
                    .child(Button::new("go").small().primary().label(format!("{} ({})", tr("Ouvrir la sélection", "Open selection"), self.picked.len())).disabled(self.picked.is_empty()).on_click(cx.listener(|t, _, w, cx| {
                        let mut v: Vec<usize> = t.picked.iter().copied().collect();
                        v.sort();
                        t.show(v, w, cx)
                    }))),
            )
    }
}
