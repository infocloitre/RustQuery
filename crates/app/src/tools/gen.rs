//! Données de test et masquage (OUT-10).

use super::place::{place, Moved, Place};
use crate::palette::Entry;
use crate::prelude::*;
use crate::workspace::open_page;
use rustquery_core::datagen::{self, Gen, Mask};

struct GenPage {
    place: Entity<Place>,
    masking: bool,
    table: String,
    names: Arc<Vec<TableDef>>,
    def: Option<TableDef>,
    gens: Vec<(String, Gen)>,
    masks: Vec<(String, Option<Mask>)>,
    params: Vec<(Entity<InputState>, Subscription)>,
    n: Entity<InputState>,
    seed: u64,
    sample: Vec<Row>,
    error: Option<Error>,
    _sub: Subscription,
}

pub fn open(conn: &str, db: &str, schema: &str, table: &str, masking: bool, window: &mut Window, cx: &mut App) {
    let pl = place(conn, db, schema, window, cx);
    let t = table.to_string();
    let p = cx.new(|cx| {
        let _sub = cx.subscribe_in(&pl, window, |t: &mut GenPage, _, _: &Moved, w, cx| t.load(w, cx));
        GenPage { place: pl, masking, table: t, names: Default::default(), def: None, gens: vec![], masks: vec![], params: vec![], n: text("1000", "", window, cx), seed: 1, sample: vec![], error: None, _sub }
    });
    open_page(p, window, cx);
}

/// Générateurs proposés, avec leur réglage en une ligne de texte.
fn kinds() -> Vec<(&'static str, Gen)> {
    vec![
        (tr("Laisser le serveur", "Leave to server"), Gen::Skip),
        ("NULL", Gen::Null),
        (tr("Suite", "Sequence"), Gen::Sequence { start: 1 }),
        (tr("Entier", "Integer"), Gen::Integer { min: 1, max: 1000 }),
        (tr("Décimal", "Decimal"), Gen::Decimal { min: 0., max: 1000., scale: 2 }),
        (tr("Vrai ou faux", "True or false"), Gen::Bool),
        (tr("Prénom", "First name"), Gen::FirstName),
        (tr("Nom", "Last name"), Gen::LastName),
        (tr("Nom complet", "Full name"), Gen::FullName),
        (tr("Courriel", "E-mail"), Gen::Email),
        (tr("Téléphone", "Phone"), Gen::Phone),
        (tr("Société", "Company"), Gen::Company),
        (tr("Rue", "Street"), Gen::Street),
        (tr("Ville", "City"), Gen::City),
        (tr("Code postal", "Postal code"), Gen::ZipCode),
        (tr("Pays", "Country"), Gen::Country),
        ("Date", Gen::Date { from: "2020-01-01".into(), to: "2026-12-31".into() }),
        (tr("Date et heure", "Date and time"), Gen::DateTime { from: "2020-01-01".into(), to: "2026-12-31".into() }),
        ("UUID", Gen::Uuid),
        (tr("Mots", "Words"), Gen::Words { count: 5 }),
        ("JSON", Gen::Json),
        (tr("Octets", "Bytes"), Gen::Bytes { len: 16 }),
        (tr("Choix dans une liste", "Pick from list"), Gen::Choice { values: vec!["a".into(), "b".into()] }),
        (tr("Valeur d'une autre table", "Value from another table"), Gen::Reference { schema: String::new(), table: "table".into(), column: "id".into() }),
    ]
}
fn same<T>(a: &T, b: &T) -> bool {
    std::mem::discriminant(a) == std::mem::discriminant(b)
}
/// Réglage affiché et modifié sous forme de texte.
fn show(g: &Gen) -> Option<(String, &'static str)> {
    Some(match g {
        Gen::Sequence { start } => (start.to_string(), tr("premier numéro", "first number")),
        Gen::Integer { min, max } => (format!("{min} ; {max}"), "min ; max"),
        Gen::Decimal { min, max, scale } => (format!("{min} ; {max} ; {scale}"), tr("min ; max ; décimales", "min ; max ; decimals")),
        Gen::Date { from, to } | Gen::DateTime { from, to } => (format!("{from} ; {to}"), tr("du ; au", "from ; to")),
        Gen::Words { count } => (count.to_string(), tr("nombre de mots", "word count")),
        Gen::Bytes { len } => (len.to_string(), tr("longueur", "length")),
        Gen::Choice { values } => (values.join(" ; "), tr("valeurs séparées par ;", "values separated by ;")),
        Gen::Reference { schema, table, column } => (format!("{schema} ; {table} ; {column}"), tr("schéma ; table ; colonne", "schema ; table ; column")),
        _ => return None,
    })
}
fn read(g: &Gen, s: &str) -> Option<Gen> {
    let p: Vec<String> = s.split(';').map(|s| s.trim().to_string()).collect();
    let at = |i: usize| p.get(i).cloned();
    Some(match g {
        Gen::Sequence { .. } => Gen::Sequence { start: at(0)?.parse().ok()? },
        Gen::Integer { .. } => {
            let (min, max) = (at(0)?.parse().ok()?, at(1)?.parse().ok()?);
            (min <= max).then_some(Gen::Integer { min, max })?
        }
        Gen::Decimal { .. } => {
            let (min, max) = (at(0)?.parse().ok()?, at(1)?.parse().ok()?);
            (min <= max).then_some(Gen::Decimal { min, max, scale: at(2)?.parse().ok()? })?
        }
        Gen::Date { .. } => Gen::Date { from: at(0)?, to: at(1)? },
        Gen::DateTime { .. } => Gen::DateTime { from: at(0)?, to: at(1)? },
        Gen::Words { .. } => Gen::Words { count: at(0)?.parse().ok()? },
        Gen::Bytes { .. } => Gen::Bytes { len: at(0)?.parse().ok()? },
        Gen::Choice { .. } => Gen::Choice { values: p.into_iter().filter(|s| !s.is_empty()).collect() },
        Gen::Reference { .. } => Gen::Reference { schema: at(0)?, table: at(1)?, column: at(2)? },
        g => g.clone(),
    })
}
fn masks() -> Vec<(&'static str, Option<Mask>)> {
    let fake = |g: Gen| Some(Mask::Fake { gen: g });
    vec![
        (tr("Ne pas toucher", "Leave as is"), None),
        ("NULL", Some(Mask::Null)),
        (tr("Texte fixe", "Fixed text"), Some(Mask::Fixed { value: "***".into() })),
        (tr("Garder le début", "Keep the start"), Some(Mask::Partial { keep: 1 })),
        (tr("Empreinte", "Hash"), Some(Mask::Hash)),
        (tr("Nom inventé", "Fake name"), fake(Gen::FullName)),
        (tr("Prénom inventé", "Fake first name"), fake(Gen::FirstName)),
        (tr("Courriel inventé", "Fake e-mail"), fake(Gen::Email)),
        (tr("Téléphone inventé", "Fake phone"), fake(Gen::Phone)),
        (tr("Rue inventée", "Fake street"), fake(Gen::Street)),
        (tr("Ville inventée", "Fake city"), fake(Gen::City)),
        (tr("Société inventée", "Fake company"), fake(Gen::Company)),
    ]
}
fn same_mask(a: &Option<Mask>, b: &Option<Mask>) -> bool {
    match (a, b) {
        (Some(Mask::Fake { gen: a }), Some(Mask::Fake { gen: b })) => same(a, b),
        (Some(a), Some(b)) => same(a, b),
        (None, None) => true,
        _ => false,
    }
}

impl GenPage {
    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let p = self.place.read(cx);
        let (Some(s), db, sc) = (p.session(cx), p.db.clone(), p.schema.clone()) else { return };
        let r = p.table(&self.table);
        let has = !self.table.is_empty();
        bg(window, cx, async move { Ok::<_, Error>((s.tables(&db, &sc).await?, if has { s.table(&r).await.ok() } else { None })) }, |t: &mut Self, r, w, cx| match r {
            Ok((v, d)) => {
                t.names = v;
                if let Some(d) = d {
                    t.set(d, w, cx);
                }
            }
            Err(e) => t.error = Some(e),
        });
    }
    fn set(&mut self, d: TableDef, window: &mut Window, cx: &mut Context<Self>) {
        self.table = d.name.clone();
        self.gens = d.columns.iter().map(|c| (c.name.clone(), datagen::guess(&d, c))).collect();
        self.masks = d.columns.iter().map(|c| (c.name.clone(), None)).collect();
        self.def = Some(d);
        self.changed(window, cx);
    }
    fn changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.params.clear();
        for i in 0..self.gens.len() {
            let v = if self.masking {
                match &self.masks[i].1 {
                    Some(Mask::Fixed { value }) => value.clone(),
                    Some(Mask::Partial { keep }) => keep.to_string(),
                    _ => String::new(),
                }
            } else {
                show(&self.gens[i].1).map(|s| s.0).unwrap_or_default()
            };
            let e = text(v, "", window, cx);
            let s = cx.subscribe(&e, move |t: &mut Self, e, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    let s = val(&e, cx);
                    if t.masking {
                        match &mut t.masks[i].1 {
                            Some(Mask::Fixed { value }) => *value = s,
                            Some(Mask::Partial { keep }) => *keep = s.trim().parse().unwrap_or(0),
                            _ => {}
                        }
                    } else if let Some(g) = read(&t.gens[i].1, &s) {
                        t.gens[i].1 = g;
                        t.preview();
                    }
                    cx.notify();
                }
            });
            self.params.push((e, s));
        }
        self.preview();
        cx.notify();
    }
    fn preview(&mut self) {
        if let (Some(d), false) = (&self.def, self.masking) {
            self.sample = datagen::sample(d, &self.gens, 5, self.seed);
        }
    }

    fn go(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let p = self.place.read(cx);
        let (Some(s), t) = (p.session(cx), p.table(&self.table)) else { return };
        let label = core(cx).conn(&p.conn).map(|c| c.label()).unwrap_or_default();
        if self.masking {
            let m: Vec<(String, Mask)> = self.masks.iter().filter_map(|(n, m)| m.clone().map(|m| (n.clone(), m))).collect();
            if m.is_empty() {
                return warn(tr("Choisissez au moins une colonne à masquer", "Choose at least one column to mask"), window, cx);
            }
            let cols = m.iter().map(|m| m.0.clone()).collect::<Vec<_>>().join(", ");
            let msg = format!("{label} ▸ {}\n{} : {cols}\n{}", t.name, tr("Colonnes remplacées", "Columns replaced"), tr("Les valeurs d'origine seront perdues.", "Original values will be lost."));
            let word = t.name.clone();
            // Clé jetable : personne ne peut refaire les empreintes.
            let key = crate::query::uuid();
            window.defer(cx, move |w, cx| {
                confirm_typed(tr("Masquer les données", "Mask data"), msg, word, w, cx, move |w, cx| {
                    let (s, t, m, key) = (s.clone(), t.clone(), m.clone(), key.clone());
                    super::job(tr("Masquage", "Masking"), w, cx, |p, c| async move {
                        let n = datagen::mask_table(&s, &t, &m, &key, &|n| p.rows(n), &c).await?;
                        Ok(format!("{} {}", count(n), tr("lignes masquées", "rows masked")))
                    }, |_, _, _| {});
                })
            });
        } else {
            let n: u64 = val(&self.n, cx).trim().parse().unwrap_or(0);
            if n == 0 {
                return;
            }
            let (g, seed) = (self.gens.clone(), self.seed);
            window.defer(cx, move |w, cx| {
                super::job(tr("Génération", "Generation"), w, cx, |p, c| async move {
                    let r = datagen::run(&s, &t, &g, n, seed, &|k| {
                        p.rows(k);
                        p.part(k, n);
                    }, &c).await?;
                    r.errors.iter().take(20).for_each(|e| p.log(e.message.clone()));
                    Ok(format!("{} {}, {} {}", count(r.written), tr("lignes créées", "rows created"), count(r.failed), tr("refusées", "rejected")))
                }, |_, _, _| {})
            });
        }
    }
}

impl Page for GenPage {
    fn title(&self, _: &App) -> Str {
        if self.masking { tr("Masquage", "Masking") } else { tr("Données de test", "Test data") }.into()
    }
    fn icon(&self) -> I {
        if self.masking { I::VenetianMask } else { I::Dices }
    }
}

impl Render for GenPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ro = core(cx).conn(&self.place.read(cx).conn).is_some_and(|c| c.read_only);
        let (names, this) = (self.names.clone(), cx.entity());
        let pick = Button::new("tb").small().outline().dropdown_caret(true).label(if self.table.is_empty() { tr("Table…", "Table…").to_string() } else { self.table.clone() }).on_click(move |_, w, cx| {
            let all = names
                .iter()
                .filter(|t| !t.view)
                .map(|d| {
                    let (this, d) = (this.clone(), d.clone());
                    Entry::new(I::Table, d.name.clone(), "", move |w, cx| this.update(cx, |t, cx| t.set(d.clone(), w, cx)))
                })
                .collect();
            crate::palette::list("Table", "", all, w, cx);
        });
        let rows: Vec<_> = self
            .def
            .iter()
            .flat_map(|d| d.columns.iter().enumerate())
            .map(|(i, c)| {
                let this = cx.entity();
                let ctl: AnyElement = if self.masking {
                    let now = masks().into_iter().find(|m| same_mask(&m.1, &self.masks[i].1)).map(|m| m.0).unwrap_or("");
                    choice(("m", i), now, masks().into_iter().map(|(l, m)| (Str::from(l), m)).collect(), move |m, w, cx| {
                        this.update(cx, |t, cx| {
                            t.masks[i].1 = m;
                            t.changed(w, cx);
                        })
                    })
                    .into_any_element()
                } else {
                    let now = kinds().into_iter().find(|k| same(&k.1, &self.gens[i].1)).map(|k| k.0).unwrap_or("");
                    choice(("g", i), now, kinds().into_iter().map(|(l, g)| (Str::from(l), g)).collect(), move |g, w, cx| {
                        this.update(cx, |t, cx| {
                            t.gens[i].1 = g;
                            t.changed(w, cx);
                        })
                    })
                    .into_any_element()
                };
                let hint = if self.masking { matches!(self.masks[i].1, Some(Mask::Fixed { .. } | Mask::Partial { .. })).then_some("") } else { show(&self.gens[i].1).map(|s| s.1) };
                h_flex().h(px(32.)).gap_3().text_sm().child(div().w(px(180.)).truncate().font_semibold().child(c.name.clone())).child(div().w(px(130.)).truncate().text_color(cx.theme().muted_foreground).child(c.type_name.clone())).child(div().w(px(220.)).child(ctl)).when_some(hint, |d, h| d.child(div().w(px(260.)).child(Input::new(&self.params[i].0).small())).child(note(h, cx)))
            })
            .collect();
        div().id("gen").size_full().overflow_y_scroll().p_4().child(
            v_flex()
                .gap_3()
                .child(field(tr("Table", "Table"), h_flex().gap_2().child(self.place.clone()).child(pick)))
                .when(!self.masking, |d| d.child(field(tr("Nombre de lignes", "Row count"), h_flex().gap_2().child(div().w(px(120.)).child(Input::new(&self.n).small())).child(Button::new("sd").small().ghost().icon(Icon::new(I::Dices)).label(tr("Autre tirage", "Another draw")).on_click(cx.listener(|t, _, _, cx| {
                    t.seed += 1;
                    t.preview();
                    cx.notify();
                }))))))
                .when_some(self.error.as_ref(), |d, e| d.child(banner(e.full(), true, cx)))
                .child(v_flex().children(rows))
                .when(!self.sample.is_empty() && !self.masking, |d| {
                    let cols: Vec<String> = self.gens.iter().map(|g| g.0.clone()).collect();
                    d.child(section(tr("Aperçu", "Preview"), cx)).child(div().id("pv").overflow_x_scroll().child(v_flex().text_sm().child(h_flex().bg(cx.theme().muted).children(cols.iter().map(|c| div().w(px(150.)).flex_shrink_0().px_2().truncate().font_semibold().child(c.clone())))).children(self.sample.iter().map(|r| h_flex().children(r.iter().map(|c| div().w(px(150.)).flex_shrink_0().px_2().truncate().when(c.is_null(), |d| d.text_color(cx.theme().muted_foreground)).child(if c.is_null() { "—".into() } else { c.str() })))))))
                })
                .when(ro, |d| d.child(banner(tr("Connexion en lecture seule.", "Read-only connection."), true, cx)))
                .child(h_flex().child(Button::new("go").small().primary().label(if self.masking { tr("Masquer…", "Mask…") } else { tr("Générer", "Generate") }).disabled(ro || self.def.is_none()).on_click(cx.listener(|t, _, w, cx| t.go(w, cx))))),
        )
    }
}
