//! Données de test et masquage de données sensibles (OUT-10).

use crate::*;
use rand::rngs::StdRng;
use rand::seq::IndexedRandom;
use rand::{Rng, SeedableRng};
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Gen {
    /// Laisse le serveur choisir.
    Skip,
    Null,
    Sequence { start: i64 },
    Integer { min: i64, max: i64 },
    Decimal { min: f64, max: f64, scale: u32 },
    Bool,
    FirstName,
    LastName,
    FullName,
    Email,
    Phone,
    Company,
    Street,
    City,
    ZipCode,
    Country,
    Date { from: String, to: String },
    DateTime { from: String, to: String },
    Uuid,
    Words { count: u32 },
    Json,
    Bytes { len: u32 },
    Choice { values: Vec<String> },
    /// Valeur existante d'une autre table.
    Reference { schema: String, table: String, column: String },
}

const FIRST: &[&str] = &["Anne", "Yann", "Soazig", "Erwan", "Marie", "Loïc", "Nolwenn", "Ronan", "Claire", "Malo", "Gwenaëlle", "Tristan", "Lena", "Hervé", "Rozenn", "Paul", "Inès", "Hugo", "Fatima", "Karim", "Léa", "Jules", "Camille", "Noé"];
const LAST: &[&str] = &["Le Goff", "Kerbrat", "Martin", "Morvan", "Le Roux", "Prigent", "Bernard", "Guéguen", "Tanguy", "Riou", "Petit", "Le Bris", "Cariou", "Dubois", "Salaün", "Quéré", "Laurent", "Benali", "Jaouen", "Moreau", "Floc'h", "Garcia"];
const CITY: &[(&str, &str)] = &[("Quimper", "29000"), ("Brest", "29200"), ("Rennes", "35000"), ("Nantes", "44000"), ("Lorient", "56100"), ("Vannes", "56000"), ("Morlaix", "29600"), ("Saint-Brieuc", "22000"), ("Paris", "75011"), ("Lyon", "69003"), ("Lille", "59000"), ("Bordeaux", "33000"), ("Toulouse", "31000"), ("Marseille", "13006")];
const STREET: &[&str] = &["rue de Kerfeunteun", "rue du Port", "avenue de la Gare", "place Saint-Corentin", "quai de l'Odet", "rue des Halles", "boulevard de la Mer", "rue Victor-Hugo", "chemin des Ajoncs", "impasse du Moulin"];
const COMPANY: &[&str] = &["Armor", "Odet", "Iroise", "Penn", "Ty Mad", "Glaz", "Atlantique", "Cornouaille", "Breizh", "Océane"];
const SUFFIX: &[&str] = &["Conseil", "Logistique", "Services", "Industries", "Distribution", "Énergie", "et Fils", "Solutions"];
const COUNTRY: &[&str] = &["France", "Belgique", "Suisse", "Canada", "Espagne", "Italie", "Allemagne", "Portugal"];
const WORDS: &[&str] = &["commande", "livraison", "client", "atelier", "marée", "projet", "facture", "rapide", "bleu", "nouveau", "stock", "port", "granit", "ouvert", "matin", "réunion", "qualité", "retour", "partiel", "urgent"];

fn ascii(s: &str) -> String {
    s.chars().flat_map(|c| c.to_lowercase()).filter_map(|c| match c { 'é' | 'è' | 'ê' | 'ë' => Some('e'), 'ï' | 'î' => Some('i'), 'ü' | 'û' => Some('u'), c if c.is_ascii_alphanumeric() => Some(c), _ => None }).collect()
}

/// Devine un générateur d'après le nom et le type de la colonne.
pub fn guess(t: &TableDef, c: &ColumnDef) -> Gen {
    if c.generated.is_some() || c.auto_increment || matches!(c.type_name.as_str(), "timestamp" | "rowversion") && c.kind == Kind::Binary {
        return Gen::Skip;
    }
    if let Some(f) = t.foreign_keys.iter().find(|f| f.columns.contains(&c.name)) {
        let i = f.columns.iter().position(|x| x == &c.name).unwrap();
        return Gen::Reference { schema: f.ref_schema.clone(), table: f.ref_table.clone(), column: f.ref_columns[i].clone() };
    }
    if !c.values.is_empty() {
        return Gen::Choice { values: c.values.clone() };
    }
    let unique = t.primary_key == [c.name.clone()] || t.indexes.iter().any(|i| i.unique && i.columns == [c.name.clone()]);
    let n = ascii(&c.name);
    let has = |v: &[&str]| v.iter().any(|x| n.contains(x));
    let year = chrono::Local::now().format("%Y").to_string().parse::<i32>().unwrap_or(2026);
    let (from, to) = (format!("{}-01-01", year - 3), format!("{year}-12-31"));
    match c.kind {
        Kind::Int if unique => Gen::Sequence { start: 1 },
        Kind::Int if has(&["annee", "year"]) => Gen::Integer { min: year as i64 - 10, max: year as i64 },
        Kind::Int if has(&["age"]) => Gen::Integer { min: 18, max: 90 },
        Kind::Int => Gen::Integer { min: 1, max: if c.type_name.starts_with("tinyint") { 120 } else { 1000 } },
        Kind::Float => Gen::Decimal { min: 0.0, max: 1000.0, scale: 3 },
        Kind::Decimal => {
            let a: Vec<i32> = c.type_name.split_once('(').map(|x| x.1.trim_end_matches(')')).into_iter().flat_map(|x| x.split(',')).filter_map(|x| x.trim().parse().ok()).collect();
            let scale = a.get(1).copied().unwrap_or(if a.is_empty() { 2 } else { 0 });
            let max = a.first().map_or(1000.0, |p| 10f64.powi((p - scale).clamp(1, 4)) - 1.0);
            Gen::Decimal { min: 0.0, max, scale: scale as u32 }
        }
        Kind::Bool | Kind::Bit => Gen::Bool,
        Kind::Date => Gen::Date { from, to },
        Kind::DateTime => Gen::DateTime { from, to },
        Kind::Time => Gen::Words { count: 0 },
        Kind::Uuid => Gen::Uuid,
        Kind::Json | Kind::Document => Gen::Json,
        Kind::Binary => Gen::Bytes { len: 16 },
        Kind::ObjectId => Gen::Skip,
        Kind::Text if has(&["mail", "courriel"]) => Gen::Email,
        Kind::Text if has(&["prenom", "firstname"]) => Gen::FirstName,
        Kind::Text if has(&["societe", "entreprise", "company", "fournisseur"]) => Gen::Company,
        Kind::Text if has(&["nomcomplet", "fullname"]) || (has(&["client", "contact"]) && has(&["nom", "name"])) => Gen::FullName,
        Kind::Text if has(&["tel", "phone", "mobile"]) => Gen::Phone,
        Kind::Text if has(&["ville", "city"]) => Gen::City,
        Kind::Text if has(&["postal", "zip"]) || n == "cp" => Gen::ZipCode,
        Kind::Text if has(&["rue", "adresse", "address", "street"]) => Gen::Street,
        Kind::Text if has(&["pays", "country"]) => Gen::Country,
        Kind::Text if n == "nom" || has(&["lastname", "surname"]) => Gen::LastName,
        Kind::Text if unique => Gen::Uuid,
        _ => Gen::Words { count: 3 },
    }
}

/// Tire une valeur. `refs` donne les valeurs existantes des clés étrangères.
pub fn value(g: &Gen, i: u64, r: &mut StdRng, refs: &HashMap<String, Vec<Cell>>) -> Option<Cell> {
    let day = |s: &str| chrono::NaiveDate::parse_from_str(s.get(..10).unwrap_or(s), "%Y-%m-%d").unwrap_or_default();
    let mut pick = |v: &[&str]| v.choose(r).unwrap().to_string();
    Some(match g {
        Gen::Skip => return None,
        Gen::Null => Cell::Null,
        Gen::Sequence { start } => Cell::Int(start + i as i64),
        Gen::Integer { min, max } => Cell::Int(r.random_range(*min..=*max.max(min))),
        Gen::Decimal { min, max, scale } => Cell::text(format!("{:.*}", *scale as usize, r.random_range(*min..=max.max(*min)))),
        Gen::Bool => Cell::Bool(r.random()),
        Gen::FirstName => Cell::Text(pick(FIRST)),
        Gen::LastName => Cell::Text(pick(LAST)),
        Gen::FullName => Cell::Text(format!("{} {}", pick(FIRST), pick(LAST))),
        // Domaine réservé aux exemples : aucun courriel ne peut partir vers une vraie personne.
        Gen::Email => Cell::Text(format!("{}.{}{}@example.com", ascii(&pick(FIRST)), ascii(&pick(LAST)), i + 1)),
        // Plage 01 99 00 réservée aux œuvres de fiction par l'Arcep.
        Gen::Phone => Cell::Text(format!("01 99 00 {:02} {:02}", r.random_range(0..100), r.random_range(0..100))),
        Gen::Company => Cell::Text(format!("{} {}", pick(COMPANY), pick(SUFFIX))),
        Gen::Street => Cell::Text(format!("{} {}", r.random_range(1..200), STREET.choose(r).unwrap())),
        Gen::City => Cell::text(CITY.choose(r).unwrap().0),
        Gen::ZipCode => Cell::text(CITY.choose(r).unwrap().1),
        Gen::Country => Cell::Text(pick(COUNTRY)),
        Gen::Date { from, to } => {
            let (a, b) = (day(from), day(to));
            Cell::Text((a + chrono::Duration::days(r.random_range(0..=(b - a).num_days().max(0)))).to_string())
        }
        Gen::DateTime { from, to } => {
            let (a, b) = (day(from).and_time(Default::default()), day(to).and_time(Default::default()));
            Cell::Text((a + chrono::Duration::seconds(r.random_range(0..=(b - a).num_seconds().max(0)))).format("%Y-%m-%d %H:%M:%S").to_string())
        }
        Gen::Uuid => Cell::Text(uuid::Builder::from_random_bytes(r.random()).into_uuid().to_string()),
        Gen::Words { count: 0 } => Cell::Text(format!("{:02}:{:02}:00", r.random_range(0..24), r.random_range(0..60))),
        Gen::Words { count } => {
            let w: Vec<&str> = (0..*count).map(|_| *WORDS.choose(r).unwrap()).collect();
            Cell::Text(w.join(" "))
        }
        Gen::Json => Cell::Text(serde_json::json!({ "etat": WORDS.choose(r).unwrap(), "niveau": r.random_range(1..10) }).to_string()),
        Gen::Bytes { len } => Cell::Bytes((0..*len).map(|_| r.random()).collect()),
        Gen::Choice { values } => Cell::text(values.choose(r)?),
        Gen::Reference { schema, table, column } => refs.get(&format!("{schema}.{table}.{column}")).and_then(|v| v.choose(r)).cloned().unwrap_or(Cell::Null),
    })
}

/// Coupe un texte à la longueur de la colonne.
fn fit(c: &ColumnDef, v: Cell) -> Cell {
    let max: Option<usize> = c.type_name.split_once('(').and_then(|x| x.1.trim_end_matches(')').parse().ok());
    match (v, max) {
        (Cell::Text(s), Some(m)) if c.kind == Kind::Text && s.chars().count() > m => Cell::Text(s.chars().take(m).collect()),
        (v, _) => v,
    }
}

pub fn sample(t: &TableDef, gens: &[(String, Gen)], n: u64, seed: u64) -> Vec<Row> {
    let mut r = StdRng::seed_from_u64(seed);
    (0..n).map(|i| gens.iter().map(|(c, g)| value(g, i, &mut r, &Default::default()).map_or(Cell::Null, |v| t.column(c).map_or(v.clone(), |c| fit(c, v)))).collect()).collect()
}

/// Remplit une table. La même graine redonne les mêmes valeurs.
pub async fn run(s: &Session, t: &TableRef, gens: &[(String, Gen)], n: u64, seed: u64, progress: &(dyn Fn(u64) + Send + Sync), cancel: &CancellationToken) -> Result<import::Report> {
    s.writable()?;
    let e = s.engine();
    let def = s.table(t).await?;
    let mut c = s.connect(&t.db).await?;
    let mut refs = HashMap::new();
    let mut gens = gens.to_vec();
    for (col, g) in &mut gens {
        match g {
            Gen::Reference { schema, table, column } => {
                let q: Query = if e == Engine::Mongo {
                    format!("db.getCollection({}).distinct({})", serde_json::Value::String(table.clone()), serde_json::Value::String(column.clone())).into()
                } else {
                    let (x, tb) = (e.ident(column), e.table(schema, table));
                    if e == Engine::SqlServer { format!("SELECT TOP 10000 {x} FROM {tb}") } else { format!("SELECT {x} FROM {tb} LIMIT 10000") }.into()
                };
                let v: Vec<Cell> = c.rows(q).await?.into_iter().filter_map(|mut r| r.pop()).map(|v| if let Cell::Json(j) = &v { j.get("value").map_or(v.clone(), Cell::from_json) } else { v }).collect();
                if v.is_empty() && def.column(col).is_some_and(|c| !c.nullable) {
                    return Err(Error::invalid(format!("{table} : {}", tr("table vide, remplissez-la d'abord", "empty table, fill it first"))));
                }
                refs.insert(format!("{schema}.{table}.{column}"), v);
            }
            // Une séquence reprend après la plus grande valeur déjà là.
            Gen::Sequence { start } if e.is_sql() => {
                let r = c.rows(format!("SELECT MAX({}) FROM {}", e.ident(col), e.full(t)).into()).await?;
                if let Some(m) = r.first().and_then(|r| r[0].i64()) {
                    *start = (*start).max(m + 1);
                }
            }
            _ => {}
        }
    }
    let used: Vec<(ColumnDef, Gen)> = gens.iter().filter(|g| g.1 != Gen::Skip).map(|(n, g)| (def.column(n).cloned().unwrap_or(ColumnDef { name: n.clone(), ..Default::default() }), g.clone())).collect();
    let cols: Vec<&ColumnDef> = used.iter().map(|u| &u.0).collect();
    let name = if e == Engine::Mongo { t.name.clone() } else { e.full(t) };
    let mut rep = import::Report::default();
    let mut rng = StdRng::seed_from_u64(seed);
    if cols.is_empty() {
        return Err(Error::invalid(tr("Aucune colonne à remplir", "No column to fill")));
    }
    let size = import::batch_size(e, cols.len()) as u64;
    let mut i = 0;
    while i < n {
        if cancel.is_cancelled() {
            return Err(Error::cancelled());
        }
        let rows: Vec<(u64, Row)> = (i..(i + size).min(n)).map(|k| (k + 1, used.iter().map(|(c, g)| fit(c, value(g, k, &mut rng, &refs).unwrap_or_default())).collect())).collect();
        rep.read += rows.len() as u64;
        import::write_batch(&mut *c, e, &name, &cols, &rows, &mut rep).await?;
        i += size;
        progress(i.min(n));
    }
    Ok(rep)
}

// ------------------------------------------------ masquage

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Mask {
    Null,
    /// Même valeur partout.
    Fixed { value: String },
    /// Garde les premiers caractères, remplace le reste par des étoiles.
    Partial { keep: u32 },
    /// Empreinte irréversible : la même entrée donne la même sortie, les jointures tiennent.
    Hash,
    /// Valeur inventée, toujours la même pour une même entrée.
    Fake { gen: Gen },
}

pub fn mask(m: &Mask, c: &ColumnDef, v: &Cell, key: &str) -> Cell {
    use sha2::{Digest, Sha256};
    if v.is_null() {
        return Cell::Null;
    }
    let digest = Sha256::digest(format!("{key}\u{1}{}", v.str()));
    let out = match m {
        Mask::Null => Cell::Null,
        Mask::Fixed { value } => Cell::text(value),
        Mask::Partial { keep } => {
            let s = v.str();
            Cell::Text(s.chars().enumerate().map(|(i, c)| if i < *keep as usize || c.is_whitespace() || c == '@' { c } else { '*' }).collect())
        }
        Mask::Hash if c.kind.numeric() => Cell::Int((u64::from_be_bytes(digest[..8].try_into().unwrap()) % 1_000_000_000) as i64),
        Mask::Hash => Cell::Text(hex::encode(&digest[..12])),
        Mask::Fake { gen } => {
            let seed = u64::from_be_bytes(digest[..8].try_into().unwrap());
            value(gen, seed % 1_000_000, &mut StdRng::seed_from_u64(seed), &Default::default()).unwrap_or(Cell::Null)
        }
    };
    fit(c, out)
}

/// Masque des colonnes sur place, par la clé de chaque ligne. `key` rend les empreintes impossibles à rejouer.
pub async fn mask_table(s: &Session, t: &TableRef, masks: &[(String, Mask)], key: &str, progress: &(dyn Fn(u64) + Send + Sync), cancel: &CancellationToken) -> Result<u64> {
    s.writable()?;
    let def = s.table(t).await?;
    if let Some(m) = masks.iter().find(|m| def.row_key().is_some_and(|k| k.contains(&m.0))) {
        return Err(Error::invalid(format!("{} : {}", m.0, tr("une colonne de clé ne se masque pas", "a key column cannot be masked"))));
    }
    let key_cols = def.row_key().ok_or_else(|| Error::invalid(grid::read_only_reason(&def).unwrap_or_default()))?;
    let mut names = key_cols;
    names.extend(masks.iter().map(|m| m.0.clone()));
    let cols: Vec<Column> = names.iter().map(|n| def.column(n).map_or(Column::new(n, "", Kind::Text), |c| Column::new(&c.name, &c.type_name, c.kind))).collect();
    // Tout est lu d'abord : on ne relit pas des lignes déjà masquées.
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let set = result::ResultSet::new("", cols.clone());
    let (r, w) = tokio::join!(transfer::stream(s, t, &names, &[], cancel, tx), async {
        while let Some(rows) = rx.recv().await {
            set.push(&rows)?;
        }
        Ok::<_, Error>(())
    });
    r?;
    w?;
    let mut done = 0;
    let first = names.len() - masks.len();
    let mut i = 0;
    while i < set.len() {
        if cancel.is_cancelled() {
            return Err(Error::cancelled());
        }
        let ch: Vec<grid::Change> = set
            .rows(i..i + 500)?
            .into_iter()
            .filter_map(|old| {
                let new: Vec<(String, grid::Val)> = masks.iter().enumerate().filter(|(k, _)| !old[first + k].is_null()).map(|(k, (n, m))| (n.clone(), grid::Val::Set(mask(m, def.column(n).unwrap_or(&Default::default()), &old[first + k], key)))).collect();
                (!new.is_empty()).then_some(grid::Change::Update { old, set: new })
            })
            .collect();
        done += grid::apply(s, &t.db, &grid::statements(s.engine(), &def, t, &cols, &ch)?).await?;
        i += 500;
        progress(done);
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn valeurs_et_masques() {
        let c = |n: &str, t: &str| ColumnDef { name: n.into(), type_name: t.into(), kind: Engine::Postgres.kind_of(t), ..Default::default() };
        let t = TableDef { columns: vec![c("id", "integer"), c("email", "varchar(12)"), c("montant", "numeric(6,2)")], primary_key: vec!["id".into()], ..Default::default() };
        let g: Vec<_> = t.columns.iter().map(|c| (c.name.clone(), guess(&t, c))).collect();
        assert_eq!(g[0].1, Gen::Sequence { start: 1 });
        assert_eq!(g[1].1, Gen::Email);
        let a = sample(&t, &g, 50, 7);
        assert_eq!(a, sample(&t, &g, 50, 7));
        assert!(a.iter().all(|r| r[1].str().len() <= 12 && r[2].f64().unwrap() < 10_000.0));
        let m = |m: Mask| mask(&m, &c("x", "text"), &Cell::text("anne@armor.fr"), "k");
        assert_eq!(m(Mask::Partial { keep: 2 }), Cell::text("an**@********"));
        assert_eq!(m(Mask::Hash), m(Mask::Hash));
        assert_eq!(m(Mask::Fake { gen: Gen::FullName }), m(Mask::Fake { gen: Gen::FullName }));
    }
}
