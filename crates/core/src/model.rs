//! Modèles de données et diagrammes entité-association (STR-05, STR-08).

use crate::*;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Model {
    pub id: String,
    pub name: String,
    pub engine: Engine,
    pub schema: String,
    pub tables: Vec<TableDef>,
    /// Place de chaque table sur le plan.
    pub positions: BTreeMap<String, (f32, f32)>,
    /// Cache les champs secondaires : seules les clés restent dessinées.
    pub compact: bool,
    /// Champs choisis à la main, par table. Ce choix passe avant `compact`.
    pub fields: BTreeMap<String, Vec<String>>,
}

impl Default for Model {
    fn default() -> Self {
        Model { id: uuid::Uuid::new_v4().to_string(), name: String::new(), engine: Engine::Postgres, schema: "public".into(), tables: vec![], positions: Default::default(), compact: false, fields: Default::default() }
    }
}

pub const ROW: f32 = 20.0;
pub const HEAD: f32 = 28.0;

/// Colonne d'une clé primaire ou étrangère.
pub fn is_key(t: &TableDef, c: &str) -> bool {
    t.primary_key.iter().any(|k| k == c) || t.foreign_keys.iter().any(|f| f.columns.iter().any(|k| k == c))
}

impl Model {
    /// Champs dessinés d'une table.
    pub fn visible<'a>(&self, t: &'a TableDef) -> Vec<&'a ColumnDef> {
        let chosen = self.fields.get(&t.name);
        t.columns.iter().filter(|c| chosen.map_or(!self.compact || is_key(t, &c.name), |f| f.contains(&c.name))).collect()
    }

    /// Montre ou cache un champ d'une table.
    pub fn toggle_field(&mut self, table: &str, column: &str) {
        let Some(t) = self.tables.iter().find(|t| t.name == table) else { return };
        let mut v: Vec<String> = self.visible(t).into_iter().map(|c| c.name.clone()).collect();
        match v.iter().position(|c| c == column) {
            Some(i) => drop(v.remove(i)),
            None => v.push(column.into()),
        }
        self.fields.insert(table.into(), v);
    }

    /// Taille d'une table dessinée.
    pub fn size(&self, t: &TableDef) -> (f32, f32) {
        let v = self.visible(t);
        let w = v.iter().map(|c| c.name.chars().count() + c.type_name.chars().count().min(24) + 5).max().unwrap_or(0).max(t.name.chars().count() + 4);
        ((w as f32 * 7.0 + 24.0).clamp(150.0, 420.0), HEAD + ROW * v.len() as f32 + 6.0)
    }

    pub fn from_tables(name: &str, engine: Engine, schema: &str, tables: Vec<TableDef>) -> Model {
        let mut m = Model { name: name.into(), engine, schema: schema.into(), tables, ..Default::default() };
        m.arrange();
        m
    }

    /// Lit un script SQL : CREATE TABLE, ALTER TABLE … ADD, CREATE INDEX, COMMENT ON.
    pub fn from_sql(name: &str, engine: Engine, schema: &str, sql: &str) -> Result<(Model, Vec<String>)> {
        let (tables, skipped) = parse_sql(engine, schema, sql);
        if tables.is_empty() {
            return Err(Error::invalid(tr("Aucune instruction CREATE TABLE lisible dans ce fichier", "No readable CREATE TABLE statement in this file")));
        }
        Ok((Self::from_tables(name, engine, schema, tables), skipped))
    }

    /// Place les tables par niveau : une table est à droite de celles qu'elle référence.
    pub fn arrange(&mut self) {
        let n = self.tables.len();
        let idx: HashMap<&str, usize> = self.tables.iter().enumerate().map(|(i, t)| (t.name.as_str(), i)).collect();
        let links: Vec<(usize, usize)> = self.tables.iter().enumerate().flat_map(|(i, t)| t.foreign_keys.iter().filter_map(|f| idx.get(f.ref_table.as_str()).copied()).filter(move |j| *j != i).map(move |j| (i, j)).collect::<Vec<_>>()).collect();
        let mut level = vec![0usize; n];
        for _ in 0..n.min(12) {
            for (a, b) in &links {
                // Les cycles sont bornés par le nombre de tours.
                if level[*a] <= level[*b] && level[*b] < 11 {
                    level[*a] = level[*b] + 1;
                }
            }
        }
        let mut cols: Vec<Vec<usize>> = vec![vec![]; 13];
        let linked = |i: usize| links.iter().any(|l| l.0 == i || l.1 == i);
        let alone: Vec<usize> = (0..n).filter(|i| !linked(*i)).collect();
        (0..n).filter(|i| linked(*i)).for_each(|i| cols[level[i]].push(i));
        cols.retain(|c| !c.is_empty());
        // Chaque table s'aligne sur la moyenne de ses voisines.
        let mut y = vec![0f32; n];
        let stack = |c: &[usize], y: &mut Vec<f32>| {
            let mut top = 0.0;
            for i in c {
                y[*i] = top;
                top += self.size(&self.tables[*i]).1 + 40.0;
            }
        };
        cols.iter().for_each(|c| stack(c, &mut y));
        for _ in 0..4 {
            for c in &mut cols {
                let key = |i: usize| {
                    let v: Vec<f32> = links.iter().filter_map(|l| if l.0 == i { Some(l.1) } else if l.1 == i { Some(l.0) } else { None }).map(|j| y[j]).collect();
                    v.iter().sum::<f32>() / v.len().max(1) as f32
                };
                let mut k: Vec<(f32, usize)> = c.iter().map(|i| (key(*i), *i)).collect();
                k.sort_by(|a, b| a.0.total_cmp(&b.0));
                *c = k.into_iter().map(|x| x.1).collect();
                stack(c, &mut y);
            }
        }
        self.positions.clear();
        let mut x = 40.0;
        let mut bottom = 0f32;
        // Un niveau trop haut est plié sur plusieurs colonnes.
        for c in &cols {
            let (mut top, mut wide) = (40.0, 0f32);
            for i in c {
                let (w, h) = self.size(&self.tables[*i]);
                if top > 40.0 && top + h > 1800.0 {
                    x += wide + 60.0;
                    top = 40.0;
                    wide = 0.0;
                }
                self.positions.insert(self.tables[*i].name.clone(), (x, top));
                top += h + 40.0;
                wide = wide.max(w);
                bottom = bottom.max(top);
            }
            x += wide + 100.0;
        }
        let width = x.max(1200.0);
        let (mut px, mut py, mut row) = (40.0, bottom + 40.0f32.min(bottom + 40.0), 0f32);
        for i in alone {
            let (w, h) = self.size(&self.tables[i]);
            if px > 40.0 && px + w > width {
                px = 40.0;
                py += row + 40.0;
                row = 0.0;
            }
            self.positions.insert(self.tables[i].name.clone(), (px, py));
            px += w + 40.0;
            row = row.max(h);
        }
    }

    pub fn position(&self, t: &str) -> (f32, f32) {
        self.positions.get(t).copied().unwrap_or((40.0, 40.0))
    }

    /// Étendue du dessin.
    pub fn extent(&self) -> (f32, f32) {
        self.tables.iter().fold((200.0, 120.0), |(w, h), t| {
            let ((x, y), (tw, th)) = (self.position(&t.name), self.size(t));
            (w.max(x + tw + 40.0), h.max(y + th + 40.0))
        })
    }

    /// Tracé d'un lien : départ, coude, arrivée.
    pub fn link(&self, t: &TableDef, f: &ForeignKey) -> Option<[(f32, f32); 4]> {
        let r = self.tables.iter().find(|x| x.name == f.ref_table)?;
        // Un champ caché : le lien part du titre de la table.
        let row = |t: &TableDef, c: Option<&String>| c.and_then(|c| self.visible(t).iter().position(|x| &x.name == c)).map_or(HEAD * 0.5, |i| HEAD + ROW * (i as f32 + 0.5));
        let ((ax, ay), (bx, by)) = (self.position(&t.name), self.position(&r.name));
        let (aw, bw) = (self.size(t).0, self.size(r).0);
        let (y1, y2) = (ay + row(t, f.columns.first()), by + row(r, f.ref_columns.first()));
        let (x1, x2, m1, m2) = if ax > bx + bw { (ax, bx + bw, -1.0, 1.0) } else if ax + aw < bx { (ax + aw, bx, 1.0, -1.0) } else { (ax + aw, bx + bw, 1.0, 1.0) };
        let gap = 24.0;
        Some([(x1, y1), (x1 + gap * m1, y1), (x2 + gap * m2, y2), (x2, y2)])
    }

    pub fn svg(&self) -> String {
        let (w, h) = self.extent();
        let esc = |s: &str| quick_xml::escape::escape(s).into_owned();
        let mut s = format!("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{h}\" viewBox=\"0 0 {w} {h}\" font-family=\"Segoe UI, Inter, DejaVu Sans, sans-serif\" font-size=\"12\"><rect width=\"{w}\" height=\"{h}\" fill=\"#ffffff\"/>");
        for t in &self.tables {
            for f in &t.foreign_keys {
                if let Some([a, b, c, d]) = self.link(t, f) {
                    let one = t.primary_key == f.columns || t.indexes.iter().any(|i| i.unique && i.columns == f.columns);
                    s += &format!("<path d=\"M{} {} L{} {} L{} {} L{} {}\" fill=\"none\" stroke=\"#64748b\" stroke-width=\"1.4\"/>", a.0, a.1, b.0, b.1, c.0, c.1, d.0, d.1);
                    // Patte d'oie côté « plusieurs », trait simple côté « un ».
                    let k = (b.0 - a.0).signum() * 10.0;
                    if !one {
                        s += &format!("<path d=\"M{} {} L{} {} M{} {} L{} {}\" stroke=\"#64748b\" stroke-width=\"1.4\"/>", a.0, a.1 - 5.0, a.0 + k, a.1, a.0, a.1 + 5.0, a.0 + k, a.1);
                    }
                    let k = (c.0 - d.0).signum() * 8.0;
                    s += &format!("<path d=\"M{} {} L{} {}\" stroke=\"#64748b\" stroke-width=\"1.4\"/>", d.0 + k, d.1 - 5.0, d.0 + k, d.1 + 5.0);
                }
            }
        }
        for t in &self.tables {
            let ((x, y), (w, h)) = (self.position(&t.name), self.size(t));
            s += &format!("<g><rect x=\"{x}\" y=\"{y}\" width=\"{w}\" height=\"{h}\" rx=\"6\" fill=\"#ffffff\" stroke=\"#94a3b8\"/><path d=\"M{x} {} v-{} a6 6 0 0 1 6 -6 h{} a6 6 0 0 1 6 6 v{} z\" fill=\"#1e3a5f\"/><text x=\"{}\" y=\"{}\" fill=\"#ffffff\" font-weight=\"bold\">{}</text>", y + HEAD, HEAD - 6.0, w - 12.0, HEAD - 6.0, x + 10.0, y + 18.0, esc(&t.name));
            for (i, c) in self.visible(t).into_iter().enumerate() {
                let cy = y + HEAD + ROW * i as f32 + 14.0;
                let pk = t.primary_key.contains(&c.name);
                let fk = t.foreign_keys.iter().any(|f| f.columns.contains(&c.name));
                let mark = if pk { "PK" } else if fk { "FK" } else { "" };
                let ty: String = c.type_name.chars().take(24).collect();
                s += &format!("<text x=\"{}\" y=\"{cy}\" font-size=\"9\" fill=\"{}\">{mark}</text><text x=\"{}\" y=\"{cy}\" fill=\"#0f172a\"{}>{}{}</text><text x=\"{}\" y=\"{cy}\" fill=\"#64748b\" text-anchor=\"end\" font-size=\"11\">{}</text>", x + 7.0, if pk { "#b45309" } else { "#0369a1" }, x + 26.0, if pk { " font-weight=\"bold\"" } else { "" }, esc(&c.name), if c.nullable { "" } else { " *" }, x + w - 8.0, esc(&ty));
            }
            s += "</g>";
        }
        s + "</svg>"
    }

    /// Enregistre le diagramme en SVG, PNG ou PDF selon l'extension.
    pub fn save(&self, path: &Path) -> Result<()> {
        let svg = self.svg();
        let data = match path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase().as_str() {
            "svg" => svg.into_bytes(),
            "png" => png(&svg, 2.0)?,
            "pdf" => pdf(&[svg])?,
            _ => return Err(Error::unsupported("SVG, PNG, PDF")),
        };
        Ok(std::fs::write(path, data)?)
    }

    /// Instructions qui amènent une base à l'état du modèle. Les tables hors modèle ne sont pas touchées.
    pub fn update_script(&self, current: &sync::Snapshot) -> Vec<String> {
        let want = sync::Snapshot { engine: self.engine, schema: self.schema.clone(), tables: self.tables.clone(), code: vec![] };
        let d = sync::compare(&want, &sync::Snapshot { code: vec![], ..current.clone() });
        sync::script(current.engine, &d.iter().filter(|d| d.state != sync::State::Removed).collect::<Vec<_>>())
    }
    pub fn create_script(&self) -> Vec<String> {
        design::create_tables(self.engine, &self.tables)
    }
}

// ------------------------------------------------ rendu

fn tree(svg: &str) -> Result<usvg::Tree> {
    use std::sync::{Arc, OnceLock};
    static FONTS: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
    let db = FONTS.get_or_init(|| {
        let mut d = usvg::fontdb::Database::new();
        d.load_system_fonts();
        Arc::new(d)
    });
    let o = usvg::Options { fontdb: db.clone(), font_family: "Segoe UI".into(), ..Default::default() };
    usvg::Tree::from_str(svg, &o).map_err(|e| Error::invalid(e.to_string()))
}

pub fn png(svg: &str, scale: f32) -> Result<Vec<u8>> {
    let t = tree(svg)?;
    // Une image de plus de 16 000 pixels de côté ne s'ouvre plus partout.
    let k = scale.min(16_000.0 / t.size().width().max(t.size().height()));
    let mut p = resvg::tiny_skia::Pixmap::new((t.size().width() * k).ceil() as u32, (t.size().height() * k).ceil() as u32).ok_or_else(|| Error::invalid("image"))?;
    resvg::render(&t, resvg::tiny_skia::Transform::from_scale(k, k), &mut p.as_mut());
    p.encode_png().map_err(|e| Error::new(ErrKind::Io, e.to_string()))
}

/// Un PDF dont chaque page est un dessin SVG.
pub fn pdf(pages: &[String]) -> Result<Vec<u8>> {
    use pdf_writer::{Content, Finish, Name, Pdf, Rect, Ref};
    let mut next = 0;
    let mut alloc = || {
        next += 1;
        Ref::new(next)
    };
    let mut out = Pdf::new();
    let (cat, tree_id) = (alloc(), alloc());
    let mut ids = vec![];
    for p in pages {
        let t = tree(p)?;
        let (chunk, svg_id) = svg2pdf::to_chunk(&t, Default::default()).map_err(|e| Error::invalid(e.to_string()))?;
        let mut map = HashMap::new();
        let chunk = chunk.renumber(|old| *map.entry(old).or_insert_with(&mut alloc));
        let svg_id = map[&svg_id];
        let (page, content) = (alloc(), alloc());
        // 96 points par pouce à l'écran, 72 sur le papier ; un PDF s'arrête à 14 400 points.
        let k = 0.75f32.min(14_400.0 / t.size().width().max(t.size().height()));
        let (w, h) = (t.size().width() * k, t.size().height() * k);
        let mut pg = out.page(page);
        pg.media_box(Rect::new(0.0, 0.0, w, h)).parent(tree_id).contents(content);
        pg.resources().x_objects().pair(Name(b"S1"), svg_id);
        pg.finish();
        let mut c = Content::new();
        c.transform([w, 0.0, 0.0, h, 0.0, 0.0]).x_object(Name(b"S1"));
        out.stream(content, &c.finish());
        out.extend(&chunk);
        ids.push(page);
    }
    out.catalog(cat).pages(tree_id);
    out.pages(tree_id).kids(ids.iter().copied()).count(ids.len() as i32);
    Ok(out.finish())
}

// ------------------------------------------------ lecture d'un script SQL

pub fn parse_sql(e: Engine, schema: &str, sql: &str) -> (Vec<TableDef>, Vec<String>) {
    use sqlparser::ast::*;
    let mut tables: Vec<TableDef> = vec![];
    let mut skipped = vec![];
    let name = |n: &ObjectName| -> (String, String) {
        let v: Vec<String> = n.0.iter().filter_map(|p| p.as_ident()).map(|i| i.value.clone()).collect();
        let last = v.last().cloned().unwrap_or_default();
        let sc = if v.len() > 1 && e.has_schemas() { v[v.len() - 2].clone() } else { schema.to_string() };
        (sc, last)
    };
    let idents = |v: &[Ident]| v.iter().map(|i| i.value.clone()).collect::<Vec<_>>();
    let cols = |v: &[IndexColumn]| -> Option<Vec<String>> { v.iter().map(|c| if let Expr::Identifier(i) = &c.column.expr { Some(i.value.clone()) } else { None }).collect() };
    let fk = |f: &ForeignKeyConstraint, own: Vec<String>| {
        let (s, t) = name(&f.foreign_table);
        let act = |a: &Option<ReferentialAction>| a.as_ref().map(|a| a.to_string()).unwrap_or_default();
        ForeignKey { name: f.name.as_ref().map(|n| n.value.clone()).unwrap_or_default(), columns: own, ref_schema: s, ref_table: t, ref_columns: idents(&f.referred_columns), on_delete: act(&f.on_delete), on_update: act(&f.on_update) }
    };
    let constraint = |t: &mut TableDef, c: &TableConstraint| {
        let n = |x: &Option<Ident>| x.as_ref().map(|i| i.value.clone()).unwrap_or_default();
        match c {
            TableConstraint::PrimaryKey(p) => {
                t.pk_name = n(&p.name);
                t.primary_key = cols(&p.columns).unwrap_or_default();
            }
            TableConstraint::Unique(u) => {
                if let Some(c) = cols(&u.columns) {
                    let nm = if u.name.is_some() { n(&u.name) } else { n(&u.index_name) };
                    t.indexes.push(IndexDef { name: if nm.is_empty() { format!("{}_{}_key", t.name, c.join("_")) } else { nm }, columns: c, unique: true, constraint: e != Engine::MySql, ..Default::default() });
                }
            }
            TableConstraint::ForeignKey(f) => t.foreign_keys.push(fk(f, idents(&f.columns))),
            TableConstraint::Check(c) => t.checks.push(CheckDef { name: n(&c.name), expr: c.expr.to_string() }),
            TableConstraint::Index(i) => {
                if let Some(c) = cols(&i.columns) {
                    t.indexes.push(IndexDef { name: n(&i.name), columns: c, ..Default::default() });
                }
            }
            _ => {}
        }
    };
    for r in lexer::split(sql, e) {
        let src = &sql[r];
        let first = lexer::significant(src, e).first().map(|t| t.text(src).to_ascii_uppercase()).unwrap_or_default();
        if !matches!(first.as_str(), "CREATE" | "ALTER" | "COMMENT") {
            continue;
        }
        let Ok(list) = sqlparser::parser::Parser::parse_sql(&*complete::dialect(e), src) else {
            skipped.push(src.chars().take(120).collect());
            continue;
        };
        for st in list {
            match st {
                Statement::CreateTable(c) => {
                    let (s, n) = name(&c.name);
                    let mut t = TableDef { schema: s, name: n, ..Default::default() };
                    for d in &c.columns {
                        let ty = d.data_type.to_string();
                        let low = ty.to_ascii_lowercase();
                        let mut k = crate::ColumnDef { name: d.name.value.clone(), nullable: true, ..Default::default() };
                        k.auto_increment = low.contains("serial");
                        k.type_name = match low.as_str() {
                            "serial" => "integer".into(),
                            "bigserial" => "bigint".into(),
                            "smallserial" => "smallint".into(),
                            _ if low.starts_with("enum") => ty.clone(),
                            _ => low,
                        };
                        if k.auto_increment {
                            k.nullable = false;
                        }
                        for o in &d.options {
                            match &o.option {
                                ColumnOption::NotNull => k.nullable = false,
                                ColumnOption::Null => k.nullable = true,
                                ColumnOption::Default(x) => k.default = Some(x.to_string()),
                                ColumnOption::PrimaryKey(_) => {
                                    t.primary_key = vec![k.name.clone()];
                                    k.nullable = false;
                                }
                                ColumnOption::Unique(_) => t.indexes.push(IndexDef { name: format!("{}_{}_key", t.name, k.name), columns: vec![k.name.clone()], unique: true, constraint: e != Engine::MySql, ..Default::default() }),
                                ColumnOption::ForeignKey(f) => t.foreign_keys.push(ForeignKey { name: o.name.as_ref().map(|n| n.value.clone()).unwrap_or(format!("{}_{}_fkey", t.name, k.name)), ..fk(f, vec![k.name.clone()]) }),
                                ColumnOption::Check(c) => t.checks.push(CheckDef { name: String::new(), expr: c.expr.to_string() }),
                                ColumnOption::Comment(c) => k.comment = c.clone(),
                                ColumnOption::Identity(_) => k.auto_increment = true,
                                ColumnOption::Generated { generation_expr: Some(x), .. } => k.generated = Some(x.to_string()),
                                ColumnOption::Generated { .. } => k.auto_increment = true,
                                ColumnOption::DialectSpecific(t) if t.iter().any(|t| t.to_string().eq_ignore_ascii_case("AUTO_INCREMENT")) => k.auto_increment = true,
                                _ => {}
                            }
                        }
                        if k.auto_increment {
                            k.nullable = false;
                        }
                        k.kind = e.kind_of(&k.type_name);
                        t.columns.push(k);
                    }
                    c.constraints.iter().for_each(|c| constraint(&mut t, c));
                    tables.push(t);
                }
                Statement::AlterTable(a) => {
                    let (s, n) = name(&a.name);
                    if let Some(t) = tables.iter_mut().find(|t| t.name == n && t.schema == s) {
                        for op in &a.operations {
                            if let AlterTableOperation::AddConstraint { constraint: c, .. } = op {
                                constraint(t, c);
                            }
                        }
                    }
                }
                Statement::CreateIndex(i) => {
                    let (s, n) = name(&i.table_name);
                    if let (Some(t), Some(c)) = (tables.iter_mut().find(|t| t.name == n && t.schema == s), cols(&i.columns)) {
                        t.indexes.push(IndexDef { name: i.name.as_ref().map(|n| name(n).1).unwrap_or_default(), columns: c, unique: i.unique, ..Default::default() });
                    }
                }
                Statement::Comment { object_type, object_name, comment, .. } => {
                    let v: Vec<String> = object_name.0.iter().filter_map(|p| p.as_ident()).map(|i| i.value.clone()).collect();
                    let text = comment.unwrap_or_default();
                    match object_type {
                        CommentObject::Table => {
                            if let Some(t) = tables.iter_mut().find(|t| Some(&t.name) == v.last()) {
                                t.comment = text;
                            }
                        }
                        CommentObject::Column if v.len() > 1 => {
                            if let Some(c) = tables.iter_mut().find(|t| t.name == v[v.len() - 2]).and_then(|t| t.columns.iter_mut().find(|c| Some(&c.name) == v.last())) {
                                c.comment = text;
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }
    // Les colonnes de clé primaire sont obligatoires ; une référence sans colonne vise la clé primaire.
    let pks: HashMap<String, Vec<String>> = tables.iter().map(|t| (t.name.clone(), t.primary_key.clone())).collect();
    for t in &mut tables {
        for c in &mut t.columns {
            if t.primary_key.contains(&c.name) {
                c.nullable = false;
            }
        }
        for f in t.foreign_keys.iter_mut().filter(|f| f.ref_columns.is_empty()) {
            f.ref_columns = pks.get(&f.ref_table).cloned().unwrap_or_default();
        }
    }
    (tables, skipped)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lire_dessiner() {
        let sql = "CREATE TABLE clients (id serial PRIMARY KEY, nom varchar(80) NOT NULL);
CREATE TABLE commandes (id int GENERATED ALWAYS AS IDENTITY, client_id int REFERENCES clients ON DELETE CASCADE, montant numeric(10,2) DEFAULT 0, PRIMARY KEY (id));
CREATE TABLE seule (a int);
CREATE UNIQUE INDEX ix ON clients (nom);
COMMENT ON COLUMN clients.nom IS 'Raison sociale';";
        let (m, sk) = Model::from_sql("x", Engine::Postgres, "public", sql).unwrap();
        assert!(sk.is_empty(), "{sk:?}");
        assert_eq!(m.tables[0].columns[1].comment, "Raison sociale");
        assert_eq!(m.tables[1].foreign_keys[0].ref_columns, ["id"]);
        assert_eq!(m.tables[1].foreign_keys[0].on_delete, "CASCADE");
        assert!(m.position("commandes").0 > m.position("clients").0);
        let mut k = m.clone();
        k.compact = true;
        let t = m.tables[1].clone();
        let names = |m: &Model| m.visible(&t).iter().map(|c| c.name.clone()).collect::<Vec<_>>();
        assert_eq!((names(&m).len(), names(&k)), (3, vec!["id".to_string(), "client_id".into()]));
        k.toggle_field("commandes", "montant");
        k.toggle_field("commandes", "client_id");
        assert_eq!(names(&k), ["id", "montant"]);
        assert!(k.svg().contains("montant") && !k.svg().contains("client_id"));
        assert_eq!(k.link(&t, &t.foreign_keys[0]).unwrap()[0].1, k.position("commandes").1 + HEAD * 0.5);
        let d = tempfile::tempdir().unwrap();
        for x in ["svg", "png", "pdf"] {
            let p = d.path().join(format!("a.{x}"));
            m.save(&p).unwrap();
            assert!(std::fs::metadata(&p).unwrap().len() > 1000);
        }
        for (e, q) in [(Engine::MySql, "CREATE TABLE `a` (`id` int unsigned NOT NULL AUTO_INCREMENT, `e` enum('x','y') DEFAULT 'x', PRIMARY KEY (`id`), KEY `k` (`e`)) ENGINE=InnoDB COMMENT='t'"), (Engine::SqlServer, "CREATE TABLE [dbo].[a] ([id] int IDENTITY(1,1) NOT NULL, [e] nvarchar(max) NULL, CONSTRAINT [pk] PRIMARY KEY CLUSTERED ([id] ASC))")] {
            let (t, sk) = parse_sql(e, e.default_schema(), q);
            assert!(sk.is_empty(), "{e:?} {sk:?}");
            assert!(t[0].columns[0].auto_increment && t[0].primary_key == ["id"], "{e:?} {t:?}");
        }
    }
}
