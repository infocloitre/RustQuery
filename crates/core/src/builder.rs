//! Assistant de requête : une description par clics devient du SQL, ou un
//! `find` MongoDB (AST-01 à AST-09). Les valeurs restent des paramètres (SEC-04).

use crate::complete::Catalog;
use crate::*;
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum JoinKind {
    #[default]
    Inner,
    Left,
    Right,
}

impl JoinKind {
    pub const ALL: [JoinKind; 3] = [JoinKind::Inner, JoinKind::Left, JoinKind::Right];
    pub fn sql(self) -> &'static str {
        match self {
            Self::Inner => "JOIN",
            Self::Left => "LEFT JOIN",
            Self::Right => "RIGHT JOIN",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Inner => tr("interne : seulement les lignes liées", "inner: only linked rows"),
            Self::Left => tr("gauche : toutes les lignes de la première table", "left: every row of the first table"),
            Self::Right => tr("droite : toutes les lignes de la table ajoutée", "right: every row of the added table"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Contains,
    NotContains,
    Starts,
    Ends,
    Between,
    In,
    NotIn,
    Null,
    NotNull,
}

impl Op {
    pub const ALL: [Op; 15] = [Op::Eq, Op::Ne, Op::Lt, Op::Le, Op::Gt, Op::Ge, Op::Contains, Op::NotContains, Op::Starts, Op::Ends, Op::Between, Op::In, Op::NotIn, Op::Null, Op::NotNull];
    /// Opérateur en langage courant (AST-03).
    pub fn label(self) -> &'static str {
        match self {
            Op::Eq => tr("est égal à", "is equal to"),
            Op::Ne => tr("est différent de", "is not equal to"),
            Op::Lt => tr("est inférieur à", "is less than"),
            Op::Le => tr("est au plus", "is at most"),
            Op::Gt => tr("est supérieur à", "is greater than"),
            Op::Ge => tr("est au moins", "is at least"),
            Op::Contains => tr("contient", "contains"),
            Op::NotContains => tr("ne contient pas", "does not contain"),
            Op::Starts => tr("commence par", "starts with"),
            Op::Ends => tr("finit par", "ends with"),
            Op::Between => tr("est entre", "is between"),
            Op::In => tr("fait partie de", "is one of"),
            Op::NotIn => tr("ne fait pas partie de", "is not one of"),
            Op::Null => tr("est vide (NULL)", "is empty (NULL)"),
            Op::NotNull => tr("est renseigné", "is filled in"),
        }
    }
    /// Nombre de valeurs attendues ; `None` : une liste.
    pub fn arity(self) -> Option<usize> {
        match self {
            Op::Null | Op::NotNull => Some(0),
            Op::Between => Some(2),
            Op::In | Op::NotIn => None,
            _ => Some(1),
        }
    }
    fn sql(self) -> &'static str {
        match self {
            Op::Eq => "=",
            Op::Ne => "<>",
            Op::Lt => "<",
            Op::Le => "<=",
            Op::Gt => ">",
            Op::Ge => ">=",
            Op::Contains | Op::Starts | Op::Ends => "LIKE",
            Op::NotContains => "NOT LIKE",
            Op::Between => "BETWEEN",
            Op::In => "IN",
            Op::NotIn => "NOT IN",
            Op::Null => "IS NULL",
            Op::NotNull => "IS NOT NULL",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Agg {
    #[default]
    None,
    Sum,
    Avg,
    Count,
    CountDistinct,
    Min,
    Max,
}

impl Agg {
    pub const ALL: [Agg; 7] = [Agg::None, Agg::Sum, Agg::Avg, Agg::Count, Agg::CountDistinct, Agg::Min, Agg::Max];
    pub fn label(self) -> &'static str {
        match self {
            Agg::None => tr("valeur", "value"),
            Agg::Sum => tr("somme", "sum"),
            Agg::Avg => tr("moyenne", "average"),
            Agg::Count => tr("nombre", "count"),
            Agg::CountDistinct => tr("nombre de valeurs distinctes", "distinct count"),
            Agg::Min => "minimum",
            Agg::Max => "maximum",
        }
    }
    fn sql(self, x: &str) -> String {
        match self {
            Agg::None => x.into(),
            Agg::Sum => format!("SUM({x})"),
            Agg::Avg => format!("AVG({x})"),
            Agg::Count => format!("COUNT({x})"),
            Agg::CountDistinct => format!("COUNT(DISTINCT {x})"),
            Agg::Min => format!("MIN({x})"),
            Agg::Max => format!("MAX({x})"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Table {
    pub schema: String,
    pub name: String,
    pub alias: String,
    /// Place sur le plan (AST-07).
    pub x: f32,
    pub y: f32,
}

/// Lie la table `right` (indice) à une table déjà présente.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Join {
    pub kind: JoinKind,
    pub left: usize,
    pub right: usize,
    /// Paires (colonne de gauche, colonne de droite).
    pub on: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Field {
    pub table: usize,
    /// `*` seulement avec « nombre ».
    pub column: String,
    pub agg: Agg,
    pub alias: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Node {
    Cond { table: usize, column: String, op: Op, values: Vec<String> },
    Group { any: bool, items: Vec<Node> },
}

impl Default for Node {
    fn default() -> Self {
        Node::Group { any: false, items: vec![] }
    }
}

impl Node {
    pub fn is_empty(&self) -> bool {
        match self {
            Node::Group { items, .. } => items.iter().all(|n| n.is_empty()),
            // Condition ajoutée dont la colonne n'est pas encore choisie.
            Node::Cond { column, .. } => column.is_empty(),
        }
    }
    /// Nœud désigné par un chemin d'indices.
    pub fn at(&mut self, path: &[usize]) -> Option<&mut Node> {
        match (path.split_first(), self) {
            (None, n) => Some(n),
            (Some((i, rest)), Node::Group { items, .. }) => items.get_mut(*i)?.at(rest),
            _ => None,
        }
    }
    pub fn remove(&mut self, path: &[usize]) {
        if let Some((last, parent)) = path.split_last() {
            if let Some(Node::Group { items, .. }) = self.at(parent) {
                if *last < items.len() {
                    items.remove(*last);
                }
            }
        }
    }
    fn tables(&mut self, f: &mut dyn FnMut(&mut usize)) {
        match self {
            Node::Cond { table, .. } => f(table),
            Node::Group { items, .. } => items.iter_mut().for_each(|n| n.tables(f)),
        }
    }
    fn drop_table(&mut self, i: usize) {
        if let Node::Group { items, .. } = self {
            items.retain(|n| !matches!(n, Node::Cond { table, .. } if *table == i));
            items.iter_mut().for_each(|n| n.drop_table(i));
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Sort {
    /// Indice d'une colonne affichée, ou colonne d'une table.
    pub field: Option<usize>,
    pub table: usize,
    pub column: String,
    pub desc: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Spec {
    pub tables: Vec<Table>,
    pub joins: Vec<Join>,
    /// Vide : toutes les colonnes.
    pub fields: Vec<Field>,
    pub filter: Node,
    /// Conditions sur les calculs : (indice de colonne affichée, opérateur, valeurs).
    pub having: Vec<(usize, Op, Vec<String>)>,
    pub sort: Vec<Sort>,
    pub limit: Option<u64>,
    pub distinct: bool,
}

/// SQL lisible, avec ses `:paramètres` et leurs valeurs à part.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Built {
    pub sql: String,
    pub params: Vec<(String, String)>,
}

impl Built {
    pub fn values(&self) -> HashMap<String, Option<String>> {
        self.params.iter().map(|(k, v)| (k.clone(), Some(v.clone()))).collect()
    }
}

impl Spec {
    /// Ajoute une table et la relie toute seule par ses clés étrangères (AST-02).
    pub fn add_table(&mut self, cat: &Catalog, schema: &str, name: &str) -> usize {
        let used: Vec<String> = self.tables.iter().map(|t| t.alias.clone()).collect();
        let n = self.tables.len();
        let alias = if cat.engine.is_sql() { complete::short_alias(name, &used) } else { String::new() };
        self.tables.push(Table { schema: schema.into(), name: name.into(), alias, x: 24. + (n % 3) as f32 * 260., y: 24. + (n / 3) as f32 * 240. });
        if let Some(new) = cat.table(schema, name) {
            for (i, t) in self.tables[..n].iter().enumerate() {
                let Some(old) = cat.table(&t.schema, &t.name) else { continue };
                let hit = |a: &TableDef, b: &TableDef| a.foreign_keys.iter().find(|f| f.ref_table == b.name && (f.ref_schema.is_empty() || f.ref_schema == b.schema)).cloned();
                let on = hit(new, old).map(|f| f.ref_columns.into_iter().zip(f.columns).collect()).or_else(|| hit(old, new).map(|f| f.columns.into_iter().zip(f.ref_columns).collect()));
                if let Some(on) = on {
                    self.joins.push(Join { kind: JoinKind::Inner, left: i, right: n, on });
                    break;
                }
            }
        }
        n
    }

    pub fn remove_table(&mut self, i: usize) {
        if i >= self.tables.len() {
            return;
        }
        self.tables.remove(i);
        self.joins.retain(|j| j.left != i && j.right != i);
        let dead: Vec<usize> = self.fields.iter().enumerate().filter(|(_, f)| f.table == i).map(|x| x.0).collect();
        for d in dead.iter().rev() {
            self.remove_field(*d);
        }
        self.sort.retain(|s| s.field.is_some() || s.table != i);
        self.filter.drop_table(i);
        let shift = |t: &mut usize| {
            if *t > i {
                *t -= 1
            }
        };
        self.joins.iter_mut().for_each(|j| {
            shift(&mut j.left);
            shift(&mut j.right);
        });
        self.fields.iter_mut().for_each(|f| shift(&mut f.table));
        self.sort.iter_mut().for_each(|s| shift(&mut s.table));
        self.filter.tables(&mut |t| {
            if *t > i {
                *t -= 1
            }
        });
    }

    pub fn remove_field(&mut self, i: usize) {
        self.fields.remove(i);
        self.sort.retain(|s| s.field != Some(i));
        self.having.retain(|h| h.0 != i);
        for f in self.sort.iter_mut().filter_map(|s| s.field.as_mut()).chain(self.having.iter_mut().map(|h| &mut h.0)) {
            if *f > i {
                *f -= 1;
            }
        }
    }

    pub fn toggle_field(&mut self, table: usize, column: &str) {
        match self.fields.iter().position(|f| f.table == table && f.column == column && f.agg == Agg::None) {
            Some(i) => self.remove_field(i),
            None => self.fields.push(Field { table, column: column.into(), ..Default::default() }),
        }
    }

    fn column(&self, e: Engine, table: usize, column: &str) -> String {
        if column == "*" {
            return "*".into();
        }
        let t = &self.tables[table.min(self.tables.len() - 1)];
        let a = if t.alias.is_empty() { &t.name } else { &t.alias };
        format!("{}.{}", e.ident(a), e.ident(column))
    }

    pub fn problem(&self) -> Option<String> {
        if self.tables.is_empty() {
            return Some(tr("Choisissez une table.", "Choose a table.").into());
        }
        let mut seen = vec![0];
        for _ in 0..self.tables.len() {
            for j in &self.joins {
                if seen.contains(&j.left) != seen.contains(&j.right) {
                    seen.push(if seen.contains(&j.left) { j.right } else { j.left });
                }
            }
        }
        (0..self.tables.len()).find(|i| !seen.contains(i)).map(|i| format!("« {} » {}", self.tables[i].name, tr("n'est reliée à aucune autre table : choisissez les colonnes de jointure.", "is not linked to any other table: choose the join columns.")))
    }

    /// Produit la requête dans le dialecte du moteur.
    pub fn build(&self, e: Engine, cat: &Catalog) -> Result<Built> {
        if let Some(p) = self.problem() {
            return Err(Error::invalid(p));
        }
        if e == Engine::Mongo {
            return self.build_find(cat);
        }
        let mut out = Built::default();
        let grouped = self.fields.iter().any(|f| f.agg != Agg::None);
        let expr = |f: &Field| f.agg.sql(&self.column(e, f.table, &f.column));
        let mut list: Vec<String> = self
            .fields
            .iter()
            .map(|f| {
                let x = expr(f);
                if f.alias.is_empty() { x } else { format!("{x} AS {}", e.ident(&f.alias)) }
            })
            .collect();
        if list.is_empty() {
            list = if self.tables.len() == 1 { vec!["*".into()] } else { self.tables.iter().map(|t| format!("{}.*", e.ident(&t.alias))).collect() };
        }
        let mut s = String::from("SELECT ");
        if self.distinct {
            s += "DISTINCT ";
        }
        if let (Engine::SqlServer, Some(n)) = (e, self.limit) {
            s += &format!("TOP {n} ");
        }
        s += &list.join(",\n       ");
        let name = |t: &Table| {
            let n = if t.schema == cat.schema && e == Engine::Postgres { e.ident(&t.name) } else { e.table(&t.schema, &t.name) };
            if t.alias.is_empty() { n } else { format!("{n} {}", e.ident(&t.alias)) }
        };
        s += &format!("\nFROM {}", name(&self.tables[0]));
        // Les jointures sortent dans un ordre où chaque table citée est déjà connue.
        let mut seen = vec![0];
        let mut left: Vec<&Join> = self.joins.iter().collect();
        while !left.is_empty() {
            let Some(k) = left.iter().position(|j| seen.contains(&j.left) || seen.contains(&j.right)) else { break };
            let j = left.remove(k);
            let on = j.on.iter().map(|(a, b)| format!("{} = {}", self.column(e, j.right, b), self.column(e, j.left, a))).collect::<Vec<_>>().join(" AND ");
            if on.is_empty() {
                return Err(Error::invalid(format!("{} {} ↔ {}", tr("Jointure sans colonnes :", "Join without columns:"), self.tables[j.left].name, self.tables[j.right].name)));
            }
            match (seen.contains(&j.left), seen.contains(&j.right)) {
                (true, true) => {
                    // Seconde liaison entre deux tables déjà jointes.
                    s += &format!("\n  AND {on}");
                }
                (from_left, _) => {
                    let new = if from_left { j.right } else { j.left };
                    let kind = match (from_left, j.kind) {
                        (false, JoinKind::Left) => JoinKind::Right,
                        (false, JoinKind::Right) => JoinKind::Left,
                        (_, k) => k,
                    };
                    seen.push(new);
                    s += &format!("\n{} {}\n  ON {on}", kind.sql(), name(&self.tables[new]));
                }
            }
        }
        if !self.filter.is_empty() {
            let w = self.node(e, &self.filter, &mut out, true)?;
            s += &format!("\nWHERE {w}");
        }
        let plain: Vec<String> = self.fields.iter().filter(|f| f.agg == Agg::None).map(expr).collect();
        if grouped && !plain.is_empty() {
            s += &format!("\nGROUP BY {}", plain.join(", "));
        }
        if !self.having.is_empty() {
            let mut h = vec![];
            for (i, op, v) in &self.having {
                let f = self.fields.get(*i).ok_or_else(|| Error::invalid("having"))?;
                h.push(self.cond(e, &expr(f), if f.alias.is_empty() { "total" } else { &f.alias }, *op, v, &mut out)?);
            }
            s += &format!("\nHAVING {}", h.join(" AND "));
        }
        if !self.sort.is_empty() {
            let o: Vec<String> = self
                .sort
                .iter()
                .map(|x| {
                    let c = match x.field.and_then(|i| self.fields.get(i)) {
                        Some(f) if !f.alias.is_empty() => e.ident(&f.alias),
                        Some(f) => expr(f),
                        None => self.column(e, x.table, &x.column),
                    };
                    if x.desc { format!("{c} DESC") } else { c }
                })
                .collect();
            s += &format!("\nORDER BY {}", o.join(", "));
        }
        if let (true, Some(n)) = (e != Engine::SqlServer, self.limit) {
            s += &format!("\nLIMIT {n}");
        }
        out.sql = s + ";";
        Ok(out)
    }

    fn node(&self, e: Engine, n: &Node, out: &mut Built, top: bool) -> Result<String> {
        Ok(match n {
            Node::Cond { table, column, op, values } => self.cond(e, &self.column(e, *table, column), column, *op, values, out)?,
            Node::Group { any, items } => {
                let mut v = vec![];
                for i in items.iter().filter(|i| !i.is_empty()) {
                    v.push(self.node(e, i, out, false)?);
                }
                let sep = match (any, top) {
                    (true, true) => "\n   OR ",
                    (false, true) => "\n  AND ",
                    (true, false) => " OR ",
                    (false, false) => " AND ",
                };
                let s = v.join(sep);
                if top || v.len() < 2 { s } else { format!("({s})") }
            }
        })
    }

    fn cond(&self, e: Engine, col: &str, name: &str, op: Op, values: &[String], out: &mut Built) -> Result<String> {
        let need = op.arity();
        if need.is_some_and(|n| values.len() < n) || (need.is_none() && values.is_empty()) {
            return Err(Error::invalid(format!("{} « {name} » {}", tr("Il manque une valeur :", "A value is missing:"), op.label())));
        }
        let mut param = |v: String| {
            let base: String = name.chars().map(|c| if c.is_alphanumeric() { c.to_ascii_lowercase() } else { '_' }).collect();
            let base = if base.starts_with(|c: char| c.is_ascii_digit()) { format!("p{base}") } else { base };
            let mut p = base.clone();
            let mut k = 2;
            while out.params.iter().any(|x| x.0 == p) {
                p = format!("{base}{k}");
                k += 1;
            }
            out.params.push((p.clone(), v));
            format!(":{p}")
        };
        let like = |v: &str| v.replace('!', "!!").replace('%', "!%").replace('_', "!_");
        Ok(match op {
            Op::Null | Op::NotNull => format!("{col} {}", op.sql()),
            Op::Contains | Op::NotContains => cast_like(e, col, op, param(format!("%{}%", like(&values[0])))),
            Op::Starts => cast_like(e, col, op, param(format!("{}%", like(&values[0])))),
            Op::Ends => cast_like(e, col, op, param(format!("%{}", like(&values[0])))),
            Op::Between => format!("{col} BETWEEN {} AND {}", param(values[0].clone()), param(values[1].clone())),
            Op::In | Op::NotIn => format!("{col} {} ({})", op.sql(), values.iter().map(|v| param(v.clone())).collect::<Vec<_>>().join(", ")),
            _ => format!("{col} {} {}", op.sql(), param(values[0].clone())),
        })
    }

    fn build_find(&self, cat: &Catalog) -> Result<Built> {
        let t = &self.tables[0];
        let mut out = Built::default();
        fn obj(v: serde_json::Value) -> String {
            crate::builder::js(&v)
        }
        let filter = if self.filter.is_empty() { "{}".to_string() } else { self.find_node(&self.filter, cat, &mut out)? };
        let coll = if t.name.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '.') { format!("db.{}", t.name) } else { format!("db.getCollection({})", serde_json::Value::String(t.name.clone())) };
        let mut s = format!("{coll}.find({filter}");
        if !self.fields.is_empty() {
            let mut p = serde_json::Map::new();
            for f in &self.fields {
                p.insert(f.column.clone(), 1.into());
            }
            if !p.contains_key("_id") {
                p.insert("_id".into(), 0.into());
            }
            s += &format!(", {}", obj(p.into()));
        }
        s += ")";
        if !self.sort.is_empty() {
            let m: serde_json::Map<_, _> = self.sort.iter().map(|x| (x.field.and_then(|i| self.fields.get(i)).map_or(x.column.clone(), |f| f.column.clone()), if x.desc { -1 } else { 1 }.into())).collect();
            s += &format!("\n  .sort({})", obj(m.into()));
        }
        if let Some(n) = self.limit {
            s += &format!("\n  .limit({n})");
        }
        out.sql = s;
        Ok(out)
    }

    fn find_node(&self, n: &Node, cat: &Catalog, out: &mut Built) -> Result<String> {
        Ok(match n {
            Node::Group { any, items } => {
                let mut v = vec![];
                for i in items.iter().filter(|i| !i.is_empty()) {
                    v.push(self.find_node(i, cat, out)?);
                }
                match v.len() {
                    1 => v.remove(0),
                    _ => format!("{{ ${}: [{}] }}", if *any { "or" } else { "and" }, v.join(", ")),
                }
            }
            Node::Cond { column, op, values, .. } => {
                if op.arity().is_some_and(|n| values.len() < n) || (op.arity().is_none() && values.is_empty()) {
                    return Err(Error::invalid(format!("{} « {column} » {}", tr("Il manque une valeur :", "A value is missing:"), op.label())));
                }
                let ty = cat.table("", &self.tables[0].name).and_then(|t| t.column(column)).map(|c| c.type_name.clone()).unwrap_or_default();
                let values: &Vec<String> = &if matches!(op, Op::Contains | Op::NotContains | Op::Starts | Op::Ends) { values.clone() } else { values.iter().map(|v| mongo_value(&ty, v)).collect() };
                let key = js_key(column);
                let base: String = column.chars().map(|c| if c.is_alphanumeric() { c } else { '_' }).collect();
                let mut param = |v: String| {
                    let mut p = base.trim_start_matches('_').to_string();
                    if p.is_empty() {
                        p = "p".into();
                    }
                    let b = p.clone();
                    let mut k = 2;
                    while out.params.iter().any(|x| x.0 == p) {
                        p = format!("{b}{k}");
                        k += 1;
                    }
                    out.params.push((p.clone(), v));
                    format!(":{p}")
                };
                let rx = |v: &str, a: &str, b: &str| format!("/{a}{}{b}/i", regex::escape(v).replace('/', "\\/"));
                let v = match op {
                    Op::Eq => param(values[0].clone()),
                    Op::Ne => format!("{{ $ne: {} }}", param(values[0].clone())),
                    Op::Lt => format!("{{ $lt: {} }}", param(values[0].clone())),
                    Op::Le => format!("{{ $lte: {} }}", param(values[0].clone())),
                    Op::Gt => format!("{{ $gt: {} }}", param(values[0].clone())),
                    Op::Ge => format!("{{ $gte: {} }}", param(values[0].clone())),
                    Op::Between => format!("{{ $gte: {}, $lte: {} }}", param(values[0].clone()), param(values[1].clone())),
                    Op::In => format!("{{ $in: [{}] }}", values.iter().map(|v| param(v.clone())).collect::<Vec<_>>().join(", ")),
                    Op::NotIn => format!("{{ $nin: [{}] }}", values.iter().map(|v| param(v.clone())).collect::<Vec<_>>().join(", ")),
                    Op::Null => "null".into(),
                    Op::NotNull => "{ $ne: null }".into(),
                    Op::Contains => param(rx(&values[0], "", "")),
                    Op::NotContains => format!("{{ $not: {} }}", param(rx(&values[0], "", ""))),
                    Op::Starts => param(rx(&values[0], "^", "")),
                    Op::Ends => param(rx(&values[0], "", "$")),
                };
                format!("{{ {key}: {v} }}")
            }
        })
    }
}

fn cast_like(e: Engine, col: &str, op: Op, p: String) -> String {
    // PostgreSQL ne compare LIKE qu'à du texte.
    let c = if e == Engine::Postgres { format!("{col}::text") } else { col.to_string() };
    format!("{c} {} {p} ESCAPE '!'", op.sql())
}

pub(crate) fn js_key(k: &str) -> String {
    if k.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$') && !k.starts_with(|c: char| c.is_ascii_digit()) {
        k.into()
    } else {
        serde_json::Value::String(k.into()).to_string()
    }
}

/// Écrit une valeur JSON à la manière de `mongosh`, clés sans guillemets.
pub fn js(v: &serde_json::Value) -> String {
    use serde_json::Value as V;
    match v {
        V::Object(o) if o.is_empty() => "{}".into(),
        V::Object(o) => format!("{{ {} }}", o.iter().map(|(k, v)| format!("{}: {}", js_key(k), js(v))).collect::<Vec<_>>().join(", ")),
        V::Array(a) => format!("[{}]", a.iter().map(js).collect::<Vec<_>>().join(", ")),
        v => v.to_string(),
    }
}

/// Requête des valeurs existantes d'une colonne (AST-06).
pub fn values_query(e: Engine, schema: &str, table: &str, column: &str, like: &str) -> Query {
    if e == Engine::Mongo {
        let m = if like.is_empty() { serde_json::json!({}) } else { serde_json::json!({ column: { "$regex": regex::escape(like), "$options": "i" } }) };
        let p = serde_json::json!([{ "$match": m }, { "$group": { "_id": format!("${column}"), "n": { "$sum": 1 } } }, { "$sort": { "n": -1 } }, { "$limit": 100 }]);
        return format!("db.getCollection({}).aggregate({p})", serde_json::Value::String(table.into())).into();
    }
    let c = e.ident(column);
    let mut b = driver::SqlBuf::new(e);
    b.push(format!("SELECT {}{c}, COUNT(*) FROM {} WHERE {c} IS NOT NULL", if e == Engine::SqlServer { "TOP 100 " } else { "" }, e.table(schema, table)));
    if !like.is_empty() {
        b.push(if e == Engine::Postgres { format!(" AND {c}::text ILIKE ") } else if e == Engine::MySql { format!(" AND CAST({c} AS CHAR) LIKE ") } else { format!(" AND CAST({c} AS nvarchar(4000)) LIKE ") });
        b.bind(Cell::text(format!("%{}%", like.replace('!', "!!").replace('%', "!%").replace('_', "!_"))), Kind::Text, "");
        b.push(" ESCAPE '!'");
    }
    b.push(format!(" GROUP BY {c} ORDER BY 2 DESC, 1{}", if e == Engine::SqlServer { "" } else { " LIMIT 100" }));
    b.query()
}

// ------------------------------------------------ rouvrir une requête écrite à la main (AST-08)

/// Relit une requête. En cas d'échec, l'erreur dit pourquoi l'assistant ne peut pas la représenter.
pub fn parse(e: Engine, cat: &Catalog, src: &str) -> Result<(Spec, Vec<(String, String)>)> {
    if e == Engine::Mongo {
        return parse_find(src);
    }
    use sqlparser::ast::*;
    let no = |fr: &'static str, en: &'static str| Error::unsupported(tr(fr, en));
    let sql = lexer::replace_params(src, e, |n| format!("'\u{1}{n}'"));
    let mut st = sqlparser::parser::Parser::parse_sql(&*complete::dialect(e), &sql).map_err(|x| Error::new(ErrKind::Syntax, x.to_string()))?;
    if st.len() != 1 {
        return Err(no("L'assistant ouvre une seule requête à la fois.", "The assistant opens one query at a time."));
    }
    let Statement::Query(q) = st.remove(0) else { return Err(no("L'assistant n'ouvre que les requêtes SELECT.", "The assistant only opens SELECT queries.")) };
    if q.with.is_some() {
        return Err(no("La requête utilise WITH : l'assistant ne sait pas la représenter.", "The query uses WITH, which the assistant cannot show."));
    }
    let SetExpr::Select(sel) = *q.body else { return Err(no("La requête combine plusieurs SELECT (UNION, EXCEPT…).", "The query combines several SELECTs (UNION, EXCEPT…).")) };
    let mut s = Spec { distinct: matches!(sel.distinct, Some(Distinct::Distinct)), ..Default::default() };
    let mut params: HashMap<String, String> = HashMap::new();
    let name_of = |i: &Ident| i.value.clone();
    let add = |s: &mut Spec, f: &TableFactor| -> Result<usize> {
        let TableFactor::Table { name, alias, args: None, .. } = f else { return Err(no("La requête lit une sous-requête ou une fonction, pas une table.", "The query reads a subquery or function, not a table.")) };
        let parts: Vec<String> = name.0.iter().filter_map(|p| p.as_ident().map(|i| i.value.clone())).collect();
        let n = parts.last().cloned().unwrap_or_default();
        let schema = if parts.len() > 1 { parts[parts.len() - 2].clone() } else { cat.schema.clone() };
        let i = s.tables.len();
        let a = alias.as_ref().map(|a| a.name.value.clone()).unwrap_or_default();
        s.tables.push(self::Table { schema, name: n, alias: a, x: 24. + (i % 3) as f32 * 260., y: 24. + (i / 3) as f32 * 240. });
        Ok(i)
    };
    if sel.from.len() != 1 {
        return Err(no("Les tables sont séparées par des virgules : utilisez JOIN pour ouvrir la requête ici.", "The tables are separated by commas: use JOIN to open the query here."));
    }
    let from = &sel.from[0];
    add(&mut s, &from.relation)?;
    let find = |s: &Spec, x: &Expr| -> Result<(usize, String)> {
        match x {
            Expr::CompoundIdentifier(v) if v.len() >= 2 => {
                let owner = &v[v.len() - 2].value;
                let i = s.tables.iter().position(|t| t.alias.eq_ignore_ascii_case(owner) || (t.alias.is_empty() && t.name.eq_ignore_ascii_case(owner))).ok_or_else(|| Error::new(ErrKind::NotFound, owner.clone()))?;
                Ok((i, v.last().unwrap().value.clone()))
            }
            Expr::Identifier(i) => {
                let hits: Vec<usize> = s.tables.iter().enumerate().filter(|(_, t)| cat.table(&t.schema, &t.name).is_some_and(|d| d.column(&i.value).is_some())).map(|x| x.0).collect();
                match hits.as_slice() {
                    [k] => Ok((*k, i.value.clone())),
                    [] if s.tables.len() == 1 => Ok((0, i.value.clone())),
                    _ => Err(Error::unsupported(format!("{} « {} »", tr("On ne sait pas à quelle table appartient", "Cannot tell which table owns"), i.value))),
                }
            }
            Expr::Cast { expr, .. } => match &**expr {
                Expr::CompoundIdentifier(_) | Expr::Identifier(_) => Err(Error::unsupported("CAST")),
                _ => Err(Error::unsupported(x.to_string())),
            },
            _ => Err(Error::unsupported(format!("{} {x}", tr("L'assistant ne connaît pas cette expression :", "The assistant does not know this expression:")))),
        }
    };
    for j in &from.joins {
        let i = add(&mut s, &j.relation)?;
        let (kind, c) = match &j.join_operator {
            JoinOperator::Join(c) | JoinOperator::Inner(c) => (JoinKind::Inner, c),
            JoinOperator::Left(c) | JoinOperator::LeftOuter(c) => (JoinKind::Left, c),
            JoinOperator::Right(c) | JoinOperator::RightOuter(c) => (JoinKind::Right, c),
            _ => return Err(no("L'assistant connaît les jointures interne, gauche et droite.", "The assistant knows inner, left and right joins.")),
        };
        let mut pairs: Vec<(usize, String, String)> = vec![];
        match c {
            JoinConstraint::Using(v) => {
                for n in v {
                    let c = n.0.last().and_then(|p| p.as_ident()).map(name_of).unwrap_or_default();
                    pairs.push((i - 1, c.clone(), c));
                }
            }
            JoinConstraint::On(x) => {
                let mut todo = vec![x];
                while let Some(x) = todo.pop() {
                    match x {
                        Expr::Nested(x) => todo.push(x),
                        Expr::BinaryOp { left, op: BinaryOperator::And, right } => todo.extend([&**right, &**left]),
                        Expr::BinaryOp { left, op: BinaryOperator::Eq, right } => {
                            let (a, b) = (find(&s, left)?, find(&s, right)?);
                            let (l, r) = if b.0 == i { (a, b) } else { (b, a) };
                            if r.0 != i || l.0 == i {
                                return Err(no("Une condition de jointure ne relie pas la nouvelle table.", "A join condition does not link the new table."));
                            }
                            pairs.push((l.0, l.1, r.1));
                        }
                        _ => return Err(no("Une jointure utilise autre chose que des égalités entre colonnes.", "A join uses something else than column equality.")),
                    }
                }
            }
            _ => return Err(no("Une jointure n'a pas de condition.", "A join has no condition.")),
        }
        let left = pairs.first().map(|p| p.0).unwrap_or(0);
        if pairs.iter().any(|p| p.0 != left) {
            return Err(no("Une jointure relie plus de deux tables à la fois.", "A join links more than two tables at once."));
        }
        s.joins.push(self::Join { kind, left, right: i, on: pairs.into_iter().map(|p| (p.1, p.2)).collect() });
    }
    let field = |s: &Spec, x: &Expr| -> Result<Field> {
        if let Expr::Function(f) = x {
            let n = f.name.to_string().to_uppercase();
            let agg = match n.as_str() {
                "SUM" => Agg::Sum,
                "AVG" => Agg::Avg,
                "COUNT" => Agg::Count,
                "MIN" => Agg::Min,
                "MAX" => Agg::Max,
                _ => return Err(Error::unsupported(format!("{} {n}()", tr("L'assistant ne connaît pas la fonction", "The assistant does not know the function")))),
            };
            let FunctionArguments::List(l) = &f.args else { return Err(Error::unsupported(n)) };
            if f.over.is_some() || f.filter.is_some() || l.args.len() != 1 {
                return Err(Error::unsupported(x.to_string()));
            }
            let agg = if agg == Agg::Count && l.duplicate_treatment == Some(DuplicateTreatment::Distinct) { Agg::CountDistinct } else { agg };
            return match &l.args[0] {
                FunctionArg::Unnamed(FunctionArgExpr::Wildcard) => Ok(Field { column: "*".into(), agg, ..Default::default() }),
                FunctionArg::Unnamed(FunctionArgExpr::Expr(x)) => find(s, x).map(|(table, column)| Field { table, column, agg, ..Default::default() }),
                _ => Err(Error::unsupported(x.to_string())),
            };
        }
        find(s, x).map(|(table, column)| Field { table, column, ..Default::default() })
    };
    let single_star = sel.projection.len() == 1 && matches!(sel.projection[0], SelectItem::Wildcard(_));
    let all_stars = sel.projection.iter().all(|p| matches!(p, SelectItem::QualifiedWildcard(..))) && sel.projection.len() == s.tables.len();
    if !single_star && !all_stars {
        for p in &sel.projection {
            match p {
                SelectItem::UnnamedExpr(x) => {
                    let f = field(&s, x)?;
                    s.fields.push(f);
                }
                SelectItem::ExprWithAlias { expr, alias } => {
                    let f = field(&s, expr)?;
                    s.fields.push(Field { alias: alias.value.clone(), ..f });
                }
                _ => return Err(no("La liste mélange « * » et des colonnes.", "The list mixes \"*\" and columns.")),
            }
        }
    }
    let grouped = s.fields.iter().any(|f| f.agg != Agg::None);
    match &sel.group_by {
        GroupByExpr::Expressions(v, m) if m.is_empty() => {
            let mut keys = vec![];
            for x in v {
                keys.push(find(&s, x)?);
            }
            let plain: Vec<_> = s.fields.iter().filter(|f| f.agg == Agg::None).map(|f| (f.table, f.column.clone())).collect();
            if !v.is_empty() && !grouped {
                s.distinct = true;
            }
            if !v.is_empty() && (keys.len() != plain.len() || !keys.iter().all(|k| plain.contains(k))) {
                return Err(no("Le regroupement porte sur des colonnes qui ne sont pas affichées.", "The grouping uses columns that are not shown."));
            }
        }
        _ => return Err(no("Forme de GROUP BY non gérée par l'assistant.", "This GROUP BY form is not supported by the assistant.")),
    }

    fn value(x: &Expr) -> Option<(String, Option<String>)> {
        match x {
            Expr::Value(v) => match &v.value {
                Value::Number(n, _) => Some((n.to_string(), None)),
                Value::SingleQuotedString(s) | Value::NationalStringLiteral(s) => Some(match s.strip_prefix('\u{1}') {
                    Some(p) => (String::new(), Some(p.to_string())),
                    None => (s.clone(), None),
                }),
                Value::Boolean(b) => Some((b.to_string(), None)),
                _ => None,
            },
            Expr::UnaryOp { op: UnaryOperator::Minus, expr } => value(expr).map(|(v, p)| (format!("-{v}"), p)),
            Expr::TypedString(t) => value(&Expr::Value(t.value.clone())),
            Expr::Nested(x) => value(x),
            _ => None,
        }
    }
    type Find<'a> = &'a dyn Fn(&Expr) -> Result<(usize, String)>;
    fn cond(x: &Expr, find: Find, params: &mut HashMap<String, String>) -> Result<Node> {
        let bad = || Error::unsupported(format!("{} {}", tr("L'assistant ne sait pas représenter la condition :", "The assistant cannot show the condition:"), x.to_string().replace('\u{1}', ":")));
        let mut take = |x: &Expr| value(x).map(|(v, p)| if let Some(p) = p { params.entry(p.clone()).or_default(); format!(":{p}") } else { v });
        Ok(match x {
            Expr::Nested(x) => cond(x, find, params)?,
            Expr::BinaryOp { left, op: op @ (BinaryOperator::And | BinaryOperator::Or), right } => {
                let any = *op == BinaryOperator::Or;
                let mut items = vec![];
                for (n, raw) in [(cond(left, find, params)?, left), (cond(right, find, params)?, right)] {
                    match n {
                        Node::Group { any: a, items: i } if a == any && !matches!(**raw, Expr::Nested(_)) => items.extend(i),
                        n => items.push(n),
                    }
                }
                Node::Group { any, items }
            }
            Expr::BinaryOp { left, op, right } => {
                let op = match op {
                    BinaryOperator::Eq => Op::Eq,
                    BinaryOperator::NotEq => Op::Ne,
                    BinaryOperator::Lt => Op::Lt,
                    BinaryOperator::LtEq => Op::Le,
                    BinaryOperator::Gt => Op::Gt,
                    BinaryOperator::GtEq => Op::Ge,
                    _ => return Err(bad()),
                };
                let (table, column) = find(left)?;
                Node::Cond { table, column, op, values: vec![take(right).ok_or_else(bad)?] }
            }
            Expr::IsNull(x) => find(x).map(|(table, column)| Node::Cond { table, column, op: Op::Null, values: vec![] })?,
            Expr::IsNotNull(x) => find(x).map(|(table, column)| Node::Cond { table, column, op: Op::NotNull, values: vec![] })?,
            Expr::Between { expr, negated: false, low, high } => {
                let (table, column) = find(expr)?;
                Node::Cond { table, column, op: Op::Between, values: vec![take(low).ok_or_else(bad)?, take(high).ok_or_else(bad)?] }
            }
            Expr::In { expr, target: InTarget::List(list), negated, .. } => {
                let (table, column) = find(expr)?;
                Node::Cond { table, column, op: if *negated { Op::NotIn } else { Op::In }, values: list.iter().map(|x| take(x).ok_or_else(bad)).collect::<Result<_>>()? }
            }
            Expr::Like { negated, expr, pattern, escape_char, .. } | Expr::ILike { negated, expr, pattern, escape_char, .. } => {
                let inner = if let Expr::Cast { expr, .. } = &**expr { expr } else { expr };
                let (table, column) = find(inner)?;
                let p = take(pattern).ok_or_else(bad)?;
                let esc = escape_char.as_ref().map(|_| '!');
                let (a, b) = (p.starts_with('%'), p.ends_with('%') && p.len() > 1);
                let mid = p.trim_start_matches('%').trim_end_matches('%').to_string();
                let clean = esc.map_or(mid.clone(), |c| mid.replace(&format!("{c}%"), "%").replace(&format!("{c}_"), "_").replace(&format!("{c}{c}"), &c.to_string()));
                if p.starts_with(':') || (esc.is_none() && mid.contains(['%', '_'])) {
                    return Err(bad());
                }
                let op = match (a, b, negated) {
                    (true, true, false) => Op::Contains,
                    (true, true, true) => Op::NotContains,
                    (false, true, false) => Op::Starts,
                    (true, false, false) => Op::Ends,
                    (false, false, false) => Op::Eq,
                    _ => return Err(bad()),
                };
                Node::Cond { table, column, op, values: vec![clean] }
            }
            _ => return Err(bad()),
        })
    }
    if let Some(w) = &sel.selection {
        let f = |x: &Expr| find(&s, x);
        let n = cond(w, &f, &mut params)?;
        s.filter = match n {
            n @ Node::Cond { .. } => Node::Group { any: false, items: vec![n] },
            g => g,
        };
    }
    if let Some(h) = &sel.having {
        // Les calculs prennent la place des colonnes.
        let f = |x: &Expr| {
            let want = field(&s, x).or_else(|e| match x {
                Expr::Identifier(i) => s.fields.iter().find(|f| f.alias.eq_ignore_ascii_case(&i.value)).cloned().ok_or(e),
                _ => Err(e),
            })?;
            s.fields.iter().position(|f| f.table == want.table && f.column == want.column && f.agg == want.agg).map(|i| (i, String::new())).ok_or_else(|| no("HAVING porte sur un calcul qui n'est pas affiché.", "HAVING uses a calculation that is not shown."))
        };
        let list = match cond(h, &f, &mut params)? {
            Node::Group { any: false, items } => items,
            n @ Node::Cond { .. } => vec![n],
            _ => return Err(no("HAVING utilise OU : l'assistant ne sait pas le représenter.", "HAVING uses OR, which the assistant cannot show.")),
        };
        for n in list {
            let Node::Cond { table, op, values, .. } = n else { return Err(no("HAVING contient des groupes.", "HAVING contains groups.")) };
            s.having.push((table, op, values));
        }
    }
    if let Some(o) = &q.order_by {
        let OrderByKind::Expressions(v) = &o.kind else { return Err(no("Tri non géré.", "Unsupported sort.")) };
        for x in v {
            let desc = matches!(x.options.sort, Some(OrderBySort::Desc));
            let by_alias = match &x.expr {
                Expr::Identifier(i) => s.fields.iter().position(|f| f.alias.eq_ignore_ascii_case(&i.value)),
                Expr::Value(v) => match &v.value {
                    Value::Number(n, _) => n.to_string().parse::<usize>().ok().and_then(|n| n.checked_sub(1)).filter(|n| *n < s.fields.len()),
                    _ => None,
                },
                _ => None,
            };
            let sort = match by_alias {
                Some(i) => Sort { field: Some(i), desc, ..Default::default() },
                None => {
                    let f = field(&s, &x.expr)?;
                    if f.agg == Agg::None {
                        Sort { field: None, table: f.table, column: f.column, desc }
                    } else {
                        let i = s.fields.iter().position(|g| g.table == f.table && g.column == f.column && g.agg == f.agg).ok_or_else(|| no("Le tri porte sur un calcul qui n'est pas affiché.", "The sort uses a calculation that is not shown."))?;
                        Sort { field: Some(i), desc, ..Default::default() }
                    }
                }
            };
            s.sort.push(sort);
        }
    }
    let num = |x: &Expr| value(x).and_then(|(v, _)| v.parse::<u64>().ok());
    if let Some(l) = &q.limit_clause {
        match l {
            LimitClause::LimitOffset { limit: Some(x), offset: None, limit_by } if limit_by.is_empty() => s.limit = Some(num(x).ok_or_else(|| no("LIMIT n'est pas un nombre.", "LIMIT is not a number."))?),
            _ => return Err(no("L'assistant ne gère pas OFFSET.", "The assistant does not support OFFSET.")),
        }
    }
    if let Some(t) = &sel.top {
        s.limit = match &t.quantity {
            Some(TopQuantity::Constant(n)) => Some(*n),
            Some(TopQuantity::Expr(x)) => num(x),
            None => None,
        };
        if t.percent || t.with_ties {
            return Err(no("TOP … PERCENT ou WITH TIES n'est pas géré.", "TOP … PERCENT or WITH TIES is not supported."));
        }
    }
    if q.fetch.is_some() {
        return Err(no("L'assistant ne gère pas FETCH.", "The assistant does not support FETCH."));
    }
    Ok((s, params.into_iter().collect()))
}

fn parse_find(src: &str) -> Result<(Spec, Vec<(String, String)>)> {
    let names = mongo_lang::params(src);
    // Chaque paramètre voyage sous forme de chaîne reconnaissable.
    let p = names.iter().map(|n| (n.clone(), bson::Bson::String(format!(":{n}")))).collect();
    let mongo_lang::Op::Cursor { cmd, .. } = mongo_lang::parse(src, &p)? else { return Err(Error::unsupported(tr("L'assistant n'ouvre que les commandes find.", "The assistant only opens find commands."))) };
    let Ok(coll) = cmd.get_str("find") else { return Err(Error::unsupported(tr("Un pipeline s'ouvre dans le constructeur d'agrégation.", "A pipeline opens in the aggregation builder."))) };
    let mut s = Spec { tables: vec![Table { name: coll.into(), ..Default::default() }], ..Default::default() };
    fn text(b: &bson::Bson) -> String {
        match b {
            bson::Bson::String(s) => s.clone(),
            b => shell(b),
        }
    }
    fn node(d: &bson::Document) -> Result<Node> {
        let bad = |k: &str| Error::unsupported(format!("{} {k}", tr("L'assistant ne sait pas représenter :", "The assistant cannot show:")));
        let mut items = vec![];
        for (k, v) in d {
            if k == "$and" || k == "$or" {
                let mut g = vec![];
                for x in v.as_array().ok_or_else(|| bad(k))? {
                    g.push(match node(x.as_document().ok_or_else(|| bad(k))?)? {
                        Node::Group { mut items, .. } if items.len() == 1 => items.remove(0),
                        n => n,
                    });
                }
                items.push(Node::Group { any: k == "$or", items: g });
                continue;
            }
            if k.starts_with('$') {
                return Err(bad(k));
            }
            let mut add = |op: Op, values: Vec<String>| items.push(Node::Cond { table: 0, column: k.clone(), op, values });
            match v {
                bson::Bson::Null => add(Op::Null, vec![]),
                bson::Bson::RegularExpression(r) => {
                    let p = r.pattern.to_string();
                    let plain = |s: &str| {
                        let mut o = String::new();
                        let mut it = s.chars();
                        while let Some(c) = it.next() {
                            if c == '\\' { o.extend(it.next()) } else if ".*+?()[]{}|^$".contains(c) { return None } else { o.push(c) }
                        }
                        Some(o)
                    };
                    let (op, body) = if let Some(x) = p.strip_prefix('^') { (Op::Starts, x) } else if let Some(x) = p.strip_suffix('$') { (Op::Ends, x) } else { (Op::Contains, p.as_str()) };
                    add(op, vec![plain(body).ok_or_else(|| bad(&p))?]);
                }
                bson::Bson::Document(o) if o.keys().next().is_some_and(|x| x.starts_with('$')) => {
                    if let (Some(a), Some(b), 2) = (o.get("$gte"), o.get("$lte"), o.len()) {
                        add(Op::Between, vec![text(a), text(b)]);
                        continue;
                    }
                    for (o, v) in o {
                        let list = || v.as_array().map(|a| a.iter().map(text).collect::<Vec<_>>()).ok_or_else(|| bad(o));
                        match o.as_str() {
                            "$eq" => add(Op::Eq, vec![text(v)]),
                            "$ne" if *v == bson::Bson::Null => add(Op::NotNull, vec![]),
                            "$ne" => add(Op::Ne, vec![text(v)]),
                            "$gt" => add(Op::Gt, vec![text(v)]),
                            "$gte" => add(Op::Ge, vec![text(v)]),
                            "$lt" => add(Op::Lt, vec![text(v)]),
                            "$lte" => add(Op::Le, vec![text(v)]),
                            "$in" => add(Op::In, list()?),
                            "$nin" => add(Op::NotIn, list()?),
                            _ => return Err(bad(o)),
                        }
                    }
                }
                v => add(Op::Eq, vec![text(v)]),
            }
        }
        Ok(Node::Group { any: false, items })
    }
    if let Ok(f) = cmd.get_document("filter") {
        s.filter = match node(f)? {
            Node::Group { any: false, mut items } if items.len() == 1 && matches!(items[0], Node::Group { .. }) => items.remove(0),
            n => n,
        };
    }
    if let Ok(p) = cmd.get_document("projection") {
        for (k, v) in p {
            if v.as_i32() == Some(1) || v.as_bool() == Some(true) {
                s.fields.push(Field { column: k.clone(), ..Default::default() });
            } else if k != "_id" {
                return Err(Error::unsupported(tr("La projection exclut ou calcule des champs.", "The projection excludes or computes fields.")));
            }
        }
    }
    if let Ok(o) = cmd.get_document("sort") {
        s.sort = o.iter().map(|(k, v)| Sort { column: k.clone(), desc: v.as_i32() == Some(-1), ..Default::default() }).collect();
    }
    s.limit = cmd.get("limit").and_then(|b| b.as_i64().or(b.as_i32().map(|i| i as i64))).map(|i| i as u64);
    if cmd.contains_key("skip") {
        return Err(Error::unsupported(tr("L'assistant ne gère pas skip.", "The assistant does not support skip.")));
    }
    Ok((s, names.into_iter().map(|n| (n, String::new())).collect()))
}

/// Écrit une saisie libre dans le type du champ : « 007 » reste un texte dans un champ texte.
pub fn mongo_value(ty: &str, v: &str) -> String {
    // Une saisie déjà typée est gardée telle quelle.
    if v.contains('(') && !matches!(mongo_lang::parse_value(v), bson::Bson::String(_)) {
        return v.into();
    }
    let q = || serde_json::Value::String(v.into()).to_string();
    match ty.split(" | ").next().unwrap_or("") {
        "string" => q(),
        "objectId" if bson::oid::ObjectId::parse_str(v).is_ok() => format!("ObjectId(\"{v}\")"),
        "date" => format!("ISODate({})", q()),
        "decimal" => format!("NumberDecimal({})", q()),
        "long" if v.parse::<i64>().is_ok() => format!("NumberLong({})", q()),
        _ => v.into(),
    }
}

/// Valeur BSON écrite comme dans `mongosh`.
pub fn shell(b: &bson::Bson) -> String {
    use bson::Bson as B;
    match b {
        B::String(s) => serde_json::Value::String(s.clone()).to_string(),
        B::ObjectId(o) => format!("ObjectId(\"{o}\")"),
        B::DateTime(d) => format!("ISODate(\"{}\")", d.try_to_rfc3339_string().unwrap_or_default()),
        B::Decimal128(d) => format!("NumberDecimal(\"{d}\")"),
        B::Int64(i) => format!("NumberLong(\"{i}\")"),
        B::Document(d) if d.is_empty() => "{}".into(),
        B::Document(d) => format!("{{ {} }}", d.iter().map(|(k, v)| format!("{}: {}", js_key(k), shell(v))).collect::<Vec<_>>().join(", ")),
        B::Array(a) => format!("[{}]", a.iter().map(shell).collect::<Vec<_>>().join(", ")),
        B::RegularExpression(r) => format!("/{}/{}", r.pattern, r.options),
        B::Binary(b) if b.subtype == bson::spec::BinarySubtype::Uuid && b.bytes.len() == 16 => format!("UUID(\"{}\")", uuid::Uuid::from_slice(&b.bytes).unwrap()),
        b => b.clone().into_relaxed_extjson().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::complete::tests::cat;
    fn spec(e: Engine) -> Spec {
        let k = cat(e);
        let mut s = Spec::default();
        s.add_table(&k, e.default_schema(), "clients");
        s.add_table(&k, e.default_schema(), "commandes");
        s.tables[1].alias = "cmd".into();
        s.fields = vec![Field { column: "nom".into(), ..Default::default() }, Field { table: 1, column: "montant".into(), agg: Agg::Sum, alias: "ca".into() }];
        s.filter = Node::Group { any: false, items: vec![Node::Cond { table: 0, column: "ville".into(), op: Op::Eq, values: vec!["Quimper".into()] }] };
        s.sort = vec![Sort { field: Some(1), desc: true, ..Default::default() }];
        s.limit = Some(100);
        s
    }
    #[test]
    fn maquette() {
        let b = spec(Engine::Postgres).build(Engine::Postgres, &cat(Engine::Postgres)).unwrap();
        assert_eq!(b.sql, "SELECT c.nom,\n       SUM(cmd.montant) AS ca\nFROM clients c\nJOIN commandes cmd\n  ON cmd.client_id = c.id\nWHERE c.ville = :ville\nGROUP BY c.nom\nORDER BY ca DESC\nLIMIT 100;");
        assert_eq!(b.params, [("ville".to_string(), "Quimper".to_string())]);
        let b = spec(Engine::SqlServer).build(Engine::SqlServer, &cat(Engine::SqlServer)).unwrap();
        assert!(b.sql.starts_with("SELECT TOP 100 c.nom") && !b.sql.contains("LIMIT"));
    }
    #[test]
    fn aller_retour() {
        for e in [Engine::Postgres, Engine::MySql, Engine::SqlServer] {
            let k = cat(e);
            let mut s = spec(e);
            s.filter = Node::Group { any: true, items: vec![Node::Cond { table: 0, column: "ville".into(), op: Op::In, values: vec!["a".into(), "b".into()] }, Node::Group { any: false, items: vec![Node::Cond { table: 1, column: "montant".into(), op: Op::Between, values: vec!["1".into(), "2".into()] }, Node::Cond { table: 0, column: "nom".into(), op: Op::NotNull, values: vec![] }] }] };
            s.having = vec![(1, Op::Gt, vec!["10".into()])];
            let b = s.build(e, &k).unwrap();
            let (p, params) = parse(e, &k, &b.sql).unwrap_or_else(|x| panic!("{e:?} {}\n{}", x.message, b.sql));
            assert_eq!(params.len(), b.params.len());
            assert_eq!(p.build(e, &k).unwrap().sql.lines().count(), b.sql.lines().count(), "{}\n{}", b.sql, p.build(e, &k).unwrap().sql);
            assert_eq!((p.tables.len(), &p.joins, &p.fields, p.limit), (2, &s.joins, &s.fields, s.limit));
        }
    }
    #[test]
    fn impossible() {
        let k = cat(Engine::Postgres);
        for (q, w) in [("WITH a AS (SELECT 1) SELECT * FROM a", "WITH"), ("SELECT 1 UNION SELECT 2", "UNION"), ("UPDATE clients SET nom = 'x'", "SELECT"), ("SELECT upper(nom) FROM clients", "UPPER")] {
            let e = parse(Engine::Postgres, &k, q).unwrap_err();
            assert!(e.message.contains(w), "{q} → {}", e.message);
        }
    }
    #[test]
    fn find() {
        let k = cat(Engine::Mongo);
        let mut s = Spec::default();
        s.add_table(&k, "", "clients");
        s.fields = vec![Field { column: "nom".into(), ..Default::default() }];
        s.filter = Node::Group { any: false, items: vec![Node::Cond { table: 0, column: "ville".into(), op: Op::Eq, values: vec!["Quimper".into()] }, Node::Cond { table: 0, column: "nom".into(), op: Op::Starts, values: vec!["Cl".into()] }] };
        s.sort = vec![Sort { column: "nom".into(), desc: true, ..Default::default() }];
        s.limit = Some(10);
        let b = s.build(Engine::Mongo, &k).unwrap();
        assert_eq!(b.sql, "db.clients.find({ $and: [{ ville: :ville }, { nom: :nom }] }, { nom: 1, _id: 0 })\n  .sort({ nom: -1 })\n  .limit(10)");
        let (p, _) = parse(Engine::Mongo, &k, "db.clients.find({ville: 'Quimper', n: {$gte: 1, $lte: 3}, nom: /^Cl/i}).sort({nom:-1})").unwrap();
        assert_eq!(p.build(Engine::Mongo, &k).unwrap().params.len(), 4);
        assert!(parse(Engine::Mongo, &k, "db.clients.aggregate([])").is_err());
    }
    #[test]
    fn retrait_de_table() {
        let mut s = spec(Engine::Postgres);
        s.remove_table(0);
        assert_eq!((s.tables.len(), s.joins.len(), s.fields.len(), s.fields[0].table, s.sort[0].field), (1, 0, 1, 0, Some(0)));
        assert!(s.filter.is_empty());
    }
}
