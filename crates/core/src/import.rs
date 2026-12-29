//! Import de fichiers : aperçu, correspondance des colonnes, rapport d'erreurs (OUT-03).

use crate::driver::{Conn, SqlBuf};
use crate::export::Format;
use crate::*;
use std::io::{BufRead, Read};
use std::path::Path;

fn io(e: impl std::fmt::Display) -> Error {
    Error::new(ErrKind::Io, e.to_string())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Options {
    pub format: Option<Format>,
    /// Vide : détecté.
    pub delimiter: Option<char>,
    pub header: bool,
    /// Texte lu comme NULL en CSV.
    pub null: String,
    /// Feuille Excel ; vide : la première.
    pub sheet: String,
    /// `utf-8`, `windows-1252`… ; vide : détecté.
    pub encoding: String,
}

impl Default for Options {
    fn default() -> Self {
        Options { format: None, delimiter: None, header: true, null: String::new(), sheet: String::new(), encoding: String::new() }
    }
}

/// Fichier ouvert : colonnes connues, lignes lues à la demande.
pub struct Reader {
    pub columns: Vec<Column>,
    rows: Box<dyn Iterator<Item = Result<Row>> + Send>,
}

impl Iterator for Reader {
    type Item = Result<Row>;
    fn next(&mut self) -> Option<Self::Item> {
        self.rows.next()
    }
}

/// Lit un texte UTF-8, UTF-16 ou Windows-1252 en UTF-8.
struct Decoded<R: Read> {
    r: R,
    d: encoding_rs::Decoder,
    out: Vec<u8>,
    pos: usize,
    end: bool,
}

impl<R: Read> Read for Decoded<R> {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        while self.pos >= self.out.len() {
            if self.end {
                return Ok(0);
            }
            let mut raw = [0u8; 16384];
            let n = self.r.read(&mut raw)?;
            self.end = n == 0;
            let mut s = String::with_capacity(self.d.max_utf8_buffer_length(n).unwrap_or(65536));
            let _ = self.d.decode_to_string(&raw[..n], &mut s, self.end);
            self.out = s.into_bytes();
            self.pos = 0;
        }
        let n = b.len().min(self.out.len() - self.pos);
        b[..n].copy_from_slice(&self.out[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

pub fn open_text(path: &Path, encoding: &str) -> Result<std::io::BufReader<Box<dyn Read + Send>>> {
    let mut f = std::fs::File::open(path)?;
    let mut head = vec![0; 65536];
    let n = f.read(&mut head)?;
    head.truncate(n);
    use std::io::Seek;
    f.rewind()?;
    let enc = match encoding_rs::Encoding::for_label(encoding.as_bytes()).or(encoding_rs::Encoding::for_bom(&head).map(|x| x.0)) {
        Some(e) => e,
        // Coupé au milieu d'un caractère : l'erreur tombe alors dans les trois derniers octets.
        None if std::str::from_utf8(&head).err().is_none_or(|e| n == 65536 && e.valid_up_to() + 4 > n) => encoding_rs::UTF_8,
        None => encoding_rs::WINDOWS_1252,
    };
    Ok(std::io::BufReader::new(Box::new(Decoded { r: f, d: enc.new_decoder(), out: vec![], pos: 0, end: false })))
}

/// Séparateur qui donne le nombre de champs le plus régulier sur les premières lignes.
pub fn sniff_delimiter(head: &str) -> char {
    [',', ';', '\t', '|']
        .into_iter()
        .max_by_key(|d| {
            let r = csv::ReaderBuilder::new().delimiter(*d as u8).has_headers(false).flexible(true).from_reader(head.as_bytes());
            let n: Vec<usize> = r.into_records().take(20).map_while(|r| r.ok()).map(|r| r.len()).collect();
            let first = n.first().copied().unwrap_or(1);
            if first < 2 {
                return 0;
            }
            n.iter().filter(|x| **x == first).count() * 1000 / n.len() + first.min(99)
        })
        .unwrap_or(',')
}

pub fn sheets(path: &Path) -> Result<Vec<String>> {
    use calamine::Reader as _;
    Ok(calamine::open_workbook_auto(path).map_err(io)?.sheet_names())
}

pub fn open(path: &Path, o: &Options) -> Result<Reader> {
    let f = o.format.or(Format::from_path(path)).ok_or_else(|| Error::unsupported(tr("Format de fichier inconnu", "Unknown file format")))?;
    match f {
        Format::Csv => open_csv(path, o),
        Format::Json => open_json(path, o),
        Format::Excel => open_excel(path, o),
        Format::Xml => open_xml(path, o),
        Format::Parquet => open_parquet(path),
        Format::Sql => Err(Error::unsupported(tr("Un fichier SQL s'exécute : utilisez « Exécuter un fichier SQL ».", "A SQL file is executed: use \"Run a SQL file\"."))),
    }
}

/// Noms uniques et non vides.
fn names(v: Vec<String>) -> Vec<Column> {
    let mut seen: Vec<String> = vec![];
    v.into_iter()
        .enumerate()
        .map(|(i, n)| {
            let base = if n.trim().is_empty() { format!("{}{}", tr("colonne", "column"), i + 1) } else { n.trim().to_string() };
            let mut x = base.clone();
            let mut k = 2;
            while seen.contains(&x) {
                x = format!("{base}_{k}");
                k += 1;
            }
            seen.push(x.clone());
            Column::new(x, "", Kind::Text)
        })
        .collect()
}

fn open_csv(path: &Path, o: &Options) -> Result<Reader> {
    let d = match o.delimiter {
        Some(d) => d,
        None => {
            let mut head = String::new();
            open_text(path, &o.encoding)?.take(65536).read_to_string(&mut head).ok();
            sniff_delimiter(&head)
        }
    };
    let mut r = csv::ReaderBuilder::new().delimiter(d as u8).has_headers(false).flexible(true).from_reader(open_text(path, &o.encoding)?).into_records();
    let first = match r.next() {
        None => return Ok(Reader { columns: vec![], rows: Box::new(std::iter::empty()) }),
        Some(x) => x.map_err(io)?,
    };
    let columns = names(if o.header { first.iter().map(|s| s.trim_start_matches('\u{feff}').to_string()).collect() } else { vec![String::new(); first.len()] });
    let null = o.null.clone();
    let conv = move |r: std::result::Result<csv::StringRecord, csv::Error>| r.map_err(io).map(|r| r.iter().map(|s| if s == null { Cell::Null } else { Cell::text(s) }).collect::<Row>());
    let lead = (!o.header).then_some(Ok(first));
    Ok(Reader { columns, rows: Box::new(lead.into_iter().chain(r).map(conv)) })
}

/// Lit un tableau JSON ou une suite d'objets, un élément à la fois.
struct JsonItems<R> {
    r: R,
    started: bool,
    array: bool,
}

impl<R: BufRead> JsonItems<R> {
    fn next_byte(&mut self) -> std::io::Result<Option<u8>> {
        loop {
            let b = self.r.fill_buf()?;
            if b.is_empty() {
                return Ok(None);
            }
            let k = b.iter().take_while(|c| c.is_ascii_whitespace()).count();
            let hit = b.get(k).copied();
            self.r.consume(k);
            if hit.is_some() {
                return Ok(hit);
            }
        }
    }
    fn item(&mut self) -> Result<Option<serde_json::Value>> {
        loop {
            match self.next_byte()? {
                None | Some(b']') => return Ok(None),
                Some(b'[') if !self.started => {
                    self.array = true;
                    self.r.consume(1);
                }
                Some(b',') if self.array => self.r.consume(1),
                Some(0xef) if !self.started => self.r.consume(3),
                Some(_) => {
                    self.started = true;
                    let mut d = serde_json::Deserializer::from_reader(&mut self.r);
                    return Ok(Some(serde_json::Value::deserialize(&mut d)?));
                }
            }
            self.started = true;
        }
    }
}

fn open_json(path: &Path, o: &Options) -> Result<Reader> {
    // Premier passage : tous les noms de champs, dans l'ordre de rencontre.
    let mut columns: Vec<Column> = vec![];
    let mut it = JsonItems { r: open_text(path, &o.encoding)?, started: false, array: false };
    while let Some(v) = it.item()? {
        let Some(m) = v.as_object() else { return Err(Error::invalid(tr("Chaque élément du JSON doit être un objet", "Each JSON item must be an object"))) };
        for (k, v) in m {
            match columns.iter_mut().find(|c| &c.name == k) {
                None => columns.push(Column::new(k, "", value::json_kind(v))),
                Some(c) if c.kind == Kind::Other => c.kind = value::json_kind(v),
                Some(c) if !v.is_null() && c.kind != value::json_kind(v) => c.kind = if c.kind.numeric() && v.is_number() { Kind::Float } else { Kind::Text },
                _ => {}
            }
        }
    }
    let mut it = JsonItems { r: open_text(path, &o.encoding)?, started: false, array: false };
    let cols = columns.clone();
    let rows = std::iter::from_fn(move || match it.item() {
        Ok(None) => None,
        Err(e) => Some(Err(e)),
        Ok(Some(v)) => Some(Ok(cols
            .iter()
            .map(|c| match v.get(&c.name) {
                Some(x) if x.is_object() && value::json_kind(x) != Kind::Document => Cell::text(value::json_display(x)),
                Some(x) => Cell::from_json(x),
                None => Cell::Null,
            })
            .collect())),
    });
    Ok(Reader { columns, rows: Box::new(rows) })
}

fn open_excel(path: &Path, o: &Options) -> Result<Reader> {
    use calamine::{Data, Reader as _};
    let mut b = calamine::open_workbook_auto(path).map_err(io)?;
    let sheet = if o.sheet.is_empty() { b.sheet_names().into_iter().next().ok_or_else(|| io("aucune feuille"))? } else { o.sheet.clone() };
    let range = b.worksheet_range(&sheet).map_err(io)?;
    let conv = |d: &Data| match d {
        Data::Empty => Cell::Null,
        Data::Int(i) => Cell::Int(*i),
        Data::Float(f) if f.fract() == 0.0 && f.abs() < 1e15 => Cell::Int(*f as i64),
        Data::Float(f) => Cell::Float(*f),
        Data::Bool(b) => Cell::Bool(*b),
        Data::String(s) => Cell::text(s),
        Data::DateTime(d) => d.as_datetime().map(|x| Cell::text(if x.time() == chrono::NaiveTime::MIN { x.format("%Y-%m-%d").to_string() } else { x.format("%Y-%m-%d %H:%M:%S").to_string() })).unwrap_or(Cell::Float(d.as_f64())),
        Data::DateTimeIso(s) | Data::DurationIso(s) => Cell::text(s),
        Data::Error(_) => Cell::Null,
    };
    let mut rows: std::collections::VecDeque<Row> = range.rows().map(|r| r.iter().map(conv).collect()).collect();
    let columns = if o.header { names(rows.pop_front().unwrap_or_default().iter().map(|c| c.str()).collect()) } else { names(vec![String::new(); range.width()]) };
    Ok(Reader { columns, rows: Box::new(rows.into_iter().map(Ok)) })
}

struct XmlRows<R: BufRead> {
    r: quick_xml::Reader<R>,
    buf: Vec<u8>,
    depth: usize,
}

impl<R: BufRead> XmlRows<R> {
    /// Un élément de second niveau est une ligne ; ses attributs et ses enfants, des colonnes.
    fn row(&mut self) -> Result<Option<Vec<(String, Cell)>>> {
        use quick_xml::events::Event as X;
        let attrs = |e: &quick_xml::events::BytesStart| -> Vec<(String, String)> { e.attributes().flatten().map(|a| (a.key.as_ref().to_string(), quick_xml::escape::unescape(&a.value).map(|v| v.into_owned()).unwrap_or_else(|_| a.value.to_string()))).collect() };
        let null = |a: &[(String, String)]| a.iter().any(|(k, v)| (k == "null" || k.ends_with(":nil")) && v == "true");
        let mut cur: Option<Vec<(String, Cell)>> = None;
        let mut text = String::new();
        let mut field: Option<(String, bool)> = None;
        loop {
            self.buf.clear();
            match self.r.read_event_into(&mut self.buf).map_err(io)? {
                X::Eof => return Ok(None),
                X::Start(e) => {
                    self.depth += 1;
                    let a = attrs(&e);
                    match self.depth {
                        2 => cur = Some(a.into_iter().map(|(k, v)| (k, Cell::text(v))).collect()),
                        3 => {
                            field = Some((e.name().as_ref().to_string(), null(&a)));
                            text.clear();
                        }
                        _ => {}
                    }
                }
                X::Empty(e) => {
                    let a = attrs(&e);
                    match self.depth {
                        1 => return Ok(Some(a.into_iter().map(|(k, v)| (k, Cell::text(v))).collect())),
                        2 => {
                            if let Some(c) = &mut cur {
                                c.push((e.name().as_ref().to_string(), if null(&a) { Cell::Null } else { Cell::text("") }));
                            }
                        }
                        _ => {}
                    }
                }
                X::Text(t) => text.push_str(&t),
                X::CData(t) => text.push_str(&t),
                X::GeneralRef(r) => text.push_str(&quick_xml::escape::unescape(&format!("&{};", &*r)).map(|s| s.into_owned()).unwrap_or_default()),
                X::End(_) => {
                    self.depth -= 1;
                    match self.depth {
                        2 => {
                            if let (Some((n, is_null)), Some(c)) = (field.take(), &mut cur) {
                                c.push((n, if is_null { Cell::Null } else { Cell::text(std::mem::take(&mut text)) }));
                            }
                        }
                        1 => return Ok(cur),
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }
}

fn open_xml(path: &Path, o: &Options) -> Result<Reader> {
    let start = || -> Result<_> { Ok(XmlRows { r: quick_xml::Reader::from_reader(open_text(path, &o.encoding)?), buf: vec![], depth: 0 }) };
    let mut x = start()?;
    let mut cols: Vec<String> = vec![];
    while let Some(r) = x.row()? {
        for (k, _) in r {
            if !cols.contains(&k) {
                cols.push(k);
            }
        }
    }
    let mut x = start()?;
    let c2 = cols.clone();
    let rows = std::iter::from_fn(move || match x.row() {
        Ok(None) => None,
        Err(e) => Some(Err(e)),
        Ok(Some(r)) => Some(Ok(c2.iter().map(|c| r.iter().find(|x| &x.0 == c).map(|x| x.1.clone()).unwrap_or_default()).collect())),
    });
    Ok(Reader { columns: cols.into_iter().map(|c| Column::new(c, "", Kind::Text)).collect(), rows: Box::new(rows) })
}

fn pq_json(f: &parquet::record::Field) -> serde_json::Value {
    use parquet::record::Field as F;
    match f {
        F::Null => serde_json::Value::Null,
        F::Bool(b) => (*b).into(),
        F::Int(i) => (*i).into(),
        F::Long(i) => (*i).into(),
        F::Float(x) => (*x).into(),
        F::Double(x) => (*x).into(),
        F::Str(s) => s.clone().into(),
        F::Group(r) => serde_json::Value::Object(r.get_column_iter().map(|(k, v)| (k.clone(), pq_json(v))).collect()),
        F::ListInternal(l) => l.elements().iter().map(pq_json).collect::<Vec<_>>().into(),
        F::MapInternal(m) => serde_json::Value::Object(m.entries().iter().map(|(k, v)| (match k { F::Str(s) => s.clone(), k => k.to_string() }, pq_json(v))).collect()),
        f => f.to_string().into(),
    }
}

fn open_parquet(path: &Path) -> Result<Reader> {
    use parquet::file::reader::{FileReader, SerializedFileReader};
    use parquet::record::Field as F;
    let r = SerializedFileReader::new(std::fs::File::open(path)?).map_err(io)?;
    let columns = r
        .metadata()
        .file_metadata()
        .schema()
        .get_fields()
        .iter()
        .map(|f| {
            use parquet::basic::Type as P;
            let k = if f.is_primitive() {
                match f.get_physical_type() {
                    P::BOOLEAN => Kind::Bool,
                    P::INT32 | P::INT64 => Kind::Int,
                    P::FLOAT | P::DOUBLE => Kind::Float,
                    _ => Kind::Text,
                }
            } else {
                Kind::Json
            };
            Column::new(f.name(), "", k)
        })
        .collect();
    let conv = |f: F| match f {
        F::Null => Cell::Null,
        F::Bool(b) => Cell::Bool(b),
        F::Byte(i) => Cell::Int(i as i64),
        F::Short(i) => Cell::Int(i as i64),
        F::Int(i) => Cell::Int(i as i64),
        F::Long(i) => Cell::Int(i),
        F::UByte(i) => Cell::Int(i as i64),
        F::UShort(i) => Cell::Int(i as i64),
        F::UInt(i) => Cell::Int(i as i64),
        F::ULong(i) => i64::try_from(i).map(Cell::Int).unwrap_or(Cell::text(i.to_string())),
        F::Float(f) => Cell::Float(f as f64),
        F::Double(f) => Cell::Float(f),
        F::Str(s) => Cell::Text(s),
        F::Bytes(b) => Cell::Bytes(b.data().to_vec()),
        F::Date(d) => Cell::text((chrono::NaiveDate::from_ymd_opt(1970, 1, 1).unwrap() + chrono::Days::new(0) + chrono::Duration::days(d as i64)).to_string()),
        F::TimestampMillis(t) => chrono::DateTime::from_timestamp_millis(t).map(|d| Cell::text(d.format("%Y-%m-%d %H:%M:%S%.f").to_string())).unwrap_or_default(),
        F::TimestampMicros(t) => chrono::DateTime::from_timestamp_micros(t).map(|d| Cell::text(d.format("%Y-%m-%d %H:%M:%S%.f").to_string())).unwrap_or_default(),
        F::Group(_) | F::ListInternal(_) | F::MapInternal(_) => Cell::text(pq_json(&f).to_string()),
        f => Cell::text(f.to_string()),
    };
    let it = parquet::record::reader::RowIter::from_file_into(Box::new(r));
    Ok(Reader { columns, rows: Box::new(it.map(move |r| r.map_err(io).map(|r| r.into_columns().into_iter().map(|c| conv(c.1)).collect()))) })
}

// ------------------------------------------------ correspondance et écriture

/// Pour chaque colonne de la table, la colonne du fichier qui l'alimente.
pub fn auto_map(table: &TableDef, file: &[Column]) -> Vec<Option<usize>> {
    let norm = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).flat_map(|c| c.to_lowercase()).map(|c| match c { 'é' | 'è' | 'ê' | 'ë' => 'e', 'à' | 'â' => 'a', 'ç' => 'c', 'ô' => 'o', 'î' | 'ï' => 'i', 'ù' | 'û' => 'u', c => c }).collect::<String>();
    table.columns.iter().map(|c| if c.generated.is_some() { None } else { file.iter().position(|f| f.name == c.name).or_else(|| file.iter().position(|f| norm(&f.name) == norm(&c.name))) }).collect()
}

/// Propose une table d'après un échantillon du fichier.
pub fn guess_table(e: Engine, schema: &str, name: &str, columns: &[Column], sample: &[Row]) -> TableDef {
    let cols = columns
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let v: Vec<&Cell> = sample.iter().filter_map(|r| r.get(i)).filter(|c| !c.is_null() && c.str() != "").collect();
            let all = |f: &dyn Fn(&str) -> bool| !v.is_empty() && v.iter().all(|c| f(&c.str()));
            let int = all(&|s| s.parse::<i64>().is_ok() && !(s.len() > 1 && s.starts_with('0')));
            let num = all(&|s| s.parse::<f64>().is_ok_and(|f| f.is_finite()) && !(s.len() > 1 && s.starts_with('0') && !s.starts_with("0.")));
            let date = all(&|s| chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok());
            let time = all(&|s| ["%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S%.f"].iter().any(|f| chrono::NaiveDateTime::parse_from_str(s.trim_end_matches('Z'), f).is_ok()));
            let boolean = all(&|s| matches!(s, "true" | "false"));
            let max = v.iter().map(|c| c.str().chars().count()).max().unwrap_or(0);
            let t = match e {
                Engine::Postgres => if boolean { "boolean" } else if int { "bigint" } else if num { "numeric" } else if date { "date" } else if time { "timestamp" } else { "text" }.to_string(),
                Engine::MySql => if boolean { "tinyint(1)".into() } else if int { "bigint".into() } else if num { "decimal(30,10)".into() } else if date { "date".into() } else if time { "datetime".into() } else if max > 200 { "longtext".into() } else { "varchar(255)".into() },
                _ => if boolean { "bit".into() } else if int { "bigint".into() } else if num { "decimal(30,10)".into() } else if date { "date".into() } else if time { "datetime2".into() } else if max > 200 { "nvarchar(max)".into() } else { "nvarchar(255)".into() },
            };
            ColumnDef { name: c.name.clone(), kind: e.kind_of(&t), type_name: t, nullable: true, ..Default::default() }
        })
        .collect();
    TableDef { schema: schema.into(), name: name.into(), columns: cols, ..Default::default() }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct RowError {
    /// Numéro de ligne du fichier, en-tête comprise.
    pub line: u64,
    pub message: String,
    pub values: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Report {
    pub read: u64,
    pub written: u64,
    pub failed: u64,
    /// Les 10 000 premières erreurs.
    pub errors: Vec<RowError>,
}

impl Report {
    /// Rapport CSV : ligne, message, valeurs.
    pub fn save(&self, path: &Path) -> Result<()> {
        let mut w = csv::WriterBuilder::new().flexible(true).from_path(path).map_err(io)?;
        w.write_record([tr("ligne", "line"), tr("erreur", "error"), tr("valeurs", "values")]).map_err(io)?;
        for e in &self.errors {
            let mut r = vec![e.line.to_string(), e.message.clone()];
            r.extend(e.values.iter().cloned());
            w.write_record(r).map_err(io)?;
        }
        Ok(w.flush()?)
    }
}

/// Insère un paquet de lignes en une instruction.
pub(crate) fn insert(e: Engine, name: &str, cols: &[&ColumnDef], rows: &[Row]) -> Query {
    let mut b = SqlBuf::new(e);
    b.push(format!("INSERT INTO {name} ({}) VALUES ", cols.iter().map(|c| e.ident(&c.name)).collect::<Vec<_>>().join(", ")));
    for (i, r) in rows.iter().enumerate() {
        b.push(if i == 0 { "(" } else { ", (" });
        for (j, c) in cols.iter().enumerate() {
            if j > 0 {
                b.push(", ");
            }
            b.bind(adapt(e, c, r.get(j).unwrap_or(&Cell::Null)), c.kind, &c.type_name);
        }
        b.push(")");
    }
    b.query()
}

/// Rend une valeur acceptable pour le type visé.
pub(crate) fn adapt(e: Engine, c: &ColumnDef, v: &Cell) -> Cell {
    match (c.kind, v) {
        // Un champ vide dans une colonne qui n'est pas du texte vaut NULL.
        (k, Cell::Text(s)) if s.is_empty() && !matches!(k, Kind::Text | Kind::Other | Kind::Enum | Kind::Binary) => Cell::Null,
        (Kind::Bool, Cell::Text(s)) => match s.trim().to_lowercase().as_str() {
            "1" | "t" | "true" | "vrai" | "oui" | "yes" | "y" | "o" => Cell::Bool(true),
            "0" | "f" | "false" | "faux" | "non" | "no" | "n" => Cell::Bool(false),
            _ => v.clone(),
        },
        (Kind::Bool, Cell::Int(i)) => Cell::Bool(*i != 0),
        (Kind::Binary, Cell::Text(s)) => s.strip_prefix("0x").and_then(|h| hex::decode(h).ok()).map(Cell::Bytes).unwrap_or_else(|| Cell::Bytes(s.clone().into_bytes())),
        (Kind::Text, Cell::Bytes(b)) => Cell::text(String::from_utf8_lossy(b)),
        (Kind::Decimal | Kind::Float, Cell::Text(s)) if s.contains(',') && !s.contains('.') => Cell::text(s.replace(',', ".").replace([' ', '\u{a0}', '\u{202f}'], "")),
        (Kind::DateTime, Cell::Text(s)) if e != Engine::Postgres => {
            // MySQL et datetime2 n'acceptent ni « T » ni décalage ; datetimeoffset le veut complet.
            match chrono::DateTime::parse_from_rfc3339(&s.replacen(' ', "T", 1)).or_else(|_| chrono::DateTime::parse_from_str(&s.replacen('T', " ", 1), "%Y-%m-%d %H:%M:%S%.f%#z")) {
                Ok(d) if c.type_name.starts_with("datetimeoffset") => Cell::text(d.format("%Y-%m-%d %H:%M:%S%.6f %:z").to_string()),
                Ok(d) => Cell::text(d.naive_utc().format("%Y-%m-%d %H:%M:%S%.6f").to_string()),
                Err(_) => Cell::text(s.replacen('T', " ", 1)),
            }
        }
        (Kind::Date, Cell::Text(s)) => match chrono::NaiveDate::parse_from_str(s.trim(), "%d/%m/%Y") {
            Ok(d) => Cell::text(d.to_string()),
            // « 2024-01-02 00:00:00 » vers une date.
            Err(_) if s.len() > 10 && s.is_char_boundary(10) && s[10..].trim_start_matches(['T', ' ', '0', ':', '.', 'Z']).is_empty() => Cell::text(&s[..10]),
            Err(_) => v.clone(),
        },
        (Kind::Array, Cell::Text(s)) if e == Engine::Postgres && s.starts_with('[') => match serde_json::from_str::<Vec<serde_json::Value>>(s) {
            Ok(a) => Cell::text(format!("{{{}}}", a.iter().map(|x| match x { serde_json::Value::Null => "NULL".into(), serde_json::Value::String(s) => format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"")), x => x.to_string() }).collect::<Vec<_>>().join(","))),
            Err(_) => v.clone(),
        },
        _ => v.clone(),
    }
}

pub(crate) fn batch_size(e: Engine, cols: usize) -> usize {
    // SQL Server : 2 100 paramètres et 1 000 lignes au plus par instruction.
    let max = if e == Engine::SqlServer { 2000 } else { 20_000 };
    (max / cols.max(1)).clamp(1, 500)
}

/// Écrit un paquet ; en cas d'échec, reprend ligne par ligne pour isoler les fautives.
pub(crate) async fn write_batch(c: &mut dyn Conn, e: Engine, name: &str, cols: &[&ColumnDef], rows: &[(u64, Row)], rep: &mut Report) -> Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    let only: Vec<Row> = rows.iter().map(|r| r.1.clone()).collect();
    if e == Engine::Mongo {
        return write_mongo(c, name, cols, rows, &only, rep).await;
    }
    c.begin().await?;
    let q = insert(e, name, cols, &only);
    match c.exec(q).await {
        Ok(_) => {
            c.commit().await?;
            rep.written += rows.len() as u64;
            return Ok(());
        }
        Err(x) if x.kind == ErrKind::Network => return Err(x),
        Err(_) => c.rollback().await?,
    }
    for (line, r) in rows {
        match c.exec(insert(e, name, cols, std::slice::from_ref(r))).await {
            Ok(_) => rep.written += 1,
            Err(x) if x.kind == ErrKind::Network => return Err(x),
            Err(x) => {
                rep.failed += 1;
                if rep.errors.len() < 10_000 {
                    rep.errors.push(RowError { line: *line, message: x.message, values: r.iter().map(|c| c.preview(200)).collect() });
                }
            }
        }
    }
    Ok(())
}

/// MongoDB n'annule pas un paquet à moitié écrit. Chaque document reçoit donc son `_id`
/// avant l'envoi : à la reprise, un `_id` déjà présent prouve que la ligne est passée.
async fn write_mongo(c: &mut dyn Conn, name: &str, cols: &[&ColumnDef], rows: &[(u64, Row)], only: &[Row], rep: &mut Report) -> Result<()> {
    let docs = mongo_docs(cols, only);
    let send = |d: Vec<bson::Bson>| -> Query { bson::Bson::Document(bson::doc! { "insert": name, "documents": d }).into_canonical_extjson().to_string().into() };
    let given = cols.iter().any(|c| c.name == "_id");
    if !given || docs.len() == 1 {
        match c.exec(send(docs.clone())).await {
            Ok(_) => {
                rep.written += rows.len() as u64;
                return Ok(());
            }
            Err(x) if x.kind == ErrKind::Network => return Err(x),
            Err(_) => {}
        }
    }
    for ((line, r), d) in rows.iter().zip(docs) {
        match c.exec(send(vec![d])).await {
            Ok(_) => rep.written += 1,
            Err(x) if !given && x.code.as_deref() == Some("11000") && x.message.contains("index: _id_") => rep.written += 1,
            Err(x) if x.kind == ErrKind::Network => return Err(x),
            Err(x) => {
                rep.failed += 1;
                if rep.errors.len() < 10_000 {
                    rep.errors.push(RowError { line: *line, message: x.message, values: r.iter().map(|c| c.preview(200)).collect() });
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn mongo_docs(cols: &[&ColumnDef], rows: &[Row]) -> Vec<bson::Bson> {
    rows
        .iter()
        .map(|r| {
            let mut d = bson::Document::new();
            if !cols.iter().any(|c| c.name == "_id") {
                d.insert("_id", bson::oid::ObjectId::new());
            }
            for (c, v) in cols.iter().zip(r) {
                let b = match v {
                    Cell::Null => continue,
                    Cell::Json(j) => bson::Bson::try_from(j.clone()).unwrap_or(bson::Bson::Null),
                    Cell::Text(s) if matches!(c.kind, Kind::Json | Kind::Array | Kind::Document) => serde_json::from_str::<serde_json::Value>(s).ok().and_then(|j| bson::Bson::try_from(j).ok()).unwrap_or_else(|| s.clone().into()),
                    Cell::Text(s) if c.kind == Kind::Text || c.type_name == "string" => s.clone().into(),
                    Cell::Text(s) if c.kind == Kind::Decimal => mongo_lang::parse_value(&format!("NumberDecimal(\"{s}\")")),
                    Cell::Text(s) if c.kind.temporal() && c.kind != Kind::Time => mongo_lang::parse_value(&format!("ISODate(\"{s}\")")),
                    Cell::Text(s) => mongo_lang::parse_value(&builder::mongo_value(&c.type_name, s)),
                    Cell::Int(i) => (*i).into(),
                    Cell::Float(f) => (*f).into(),
                    Cell::Bool(b) => (*b).into(),
                    Cell::Bytes(b) => bson::Binary { subtype: bson::spec::BinarySubtype::Generic, bytes: b.clone() }.into(),
                };
                d.insert(c.name.clone(), b);
            }
            d.into()
        })
        .collect()
}

/// Importe un fichier. `map[i]` donne la colonne du fichier pour la i-ème colonne de la table.
pub async fn run(s: &Session, t: &TableRef, def: &TableDef, reader: Reader, map: &[Option<usize>], header: bool, progress: &(dyn Fn(&Report) + Send + Sync), cancel: &CancellationToken) -> Result<Report> {
    s.writable()?;
    let e = s.engine();
    let pairs: Vec<(&ColumnDef, usize)> = def.columns.iter().zip(map).filter_map(|(c, m)| m.map(|m| (c, m))).collect();
    if pairs.is_empty() {
        return Err(Error::invalid(tr("Aucune colonne n'est associée", "No column is mapped")));
    }
    let cols: Vec<&ColumnDef> = pairs.iter().map(|p| p.0).collect();
    let mut c = s.connect(&t.db).await?;
    let name = if e == Engine::Mongo { t.name.clone() } else { e.full(t) };
    let forced = e == Engine::SqlServer && cols.iter().any(|c| c.auto_increment);
    if forced {
        c.exec(format!("SET IDENTITY_INSERT {name} ON").into()).await?;
    }
    // Clés MongoDB fournies : une ligne à la fois, pour savoir laquelle est refusée.
    let size = if e == Engine::Mongo && cols.iter().any(|c| c.name == "_id") { 1 } else { batch_size(e, cols.len()) };
    let mut rep = Report::default();
    let mut batch = vec![];
    // La lecture du fichier se fait sur un fil à part.
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<Result<Row>>>(4);
    let stop = cancel.clone();
    tokio::task::spawn_blocking(move || {
        let mut v = vec![];
        for r in reader {
            v.push(r);
            if v.len() == 500 {
                if stop.is_cancelled() || tx.blocking_send(std::mem::take(&mut v)).is_err() {
                    return;
                }
            }
        }
        let _ = tx.blocking_send(v);
    });
    while let Some(part) = rx.recv().await {
        if cancel.is_cancelled() {
            return Err(Error::cancelled());
        }
        for r in part {
            rep.read += 1;
            let line = rep.read + header as u64;
            match r {
                Ok(r) => batch.push((line, pairs.iter().map(|p| r.get(p.1).cloned().unwrap_or_default()).collect::<Row>())),
                Err(x) => {
                    rep.failed += 1;
                    rep.errors.push(RowError { line, message: x.message, values: vec![] });
                }
            }
            if batch.len() >= size {
                write_batch(&mut *c, e, &name, &cols, &batch, &mut rep).await?;
                batch.clear();
                progress(&rep);
            }
        }
    }
    write_batch(&mut *c, e, &name, &cols, &batch, &mut rep).await?;
    progress(&rep);
    if e == Engine::Postgres {
        sync_sequences(&mut *c, def, &name, &cols).await?;
    }
    Ok(rep)
}

/// Après des identifiants imposés, la séquence PostgreSQL doit repartir plus loin.
pub(crate) async fn sync_sequences(c: &mut dyn Conn, def: &TableDef, name: &str, cols: &[&ColumnDef]) -> Result<()> {
    let e = Engine::Postgres;
    for k in def.columns.iter().filter(|k| k.auto_increment && cols.iter().any(|c| c.name == k.name)) {
        let id = e.ident(&k.name);
        c.rows(format!("SELECT setval(pg_get_serial_sequence({}, {}), max({id})) FROM {name} HAVING max({id}) IS NOT NULL", e.string(name), e.string(&k.name)).into()).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    #[test]
    fn aller_retour_fichiers() {
        let d = tempfile::tempdir().unwrap();
        let cols = vec![Column::new("id", "int", Kind::Int), Column::new("nom", "text", Kind::Text), Column::new("prix", "numeric", Kind::Decimal), Column::new("ok", "bool", Kind::Bool)];
        let rows: Vec<Row> = (0..2500).map(|i| vec![Cell::Int(i), if i % 7 == 0 { Cell::Null } else { Cell::text(format!("é <&> \"{i}\"; ,\nfin")) }, Cell::text(format!("{i}.50")), Cell::Bool(i % 2 == 0)]).collect();
        let set = Arc::new(result::ResultSet::from_rows("", cols, &rows));
        for f in [Format::Csv, Format::Json, Format::Excel, Format::Xml, Format::Parquet] {
            let p = d.path().join(format!("a.{}", f.ext()));
            let n = export::result(&set, &p, &export::Options { format: f, delimiter: ';', bom: f == Format::Csv, ..Default::default() }, &|_| {}, &CancellationToken::new()).unwrap();
            assert_eq!(n, 2500);
            let r = open(&p, &Options::default()).unwrap();
            assert_eq!(r.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["id", "nom", "prix", "ok"], "{f:?}");
            let back: Vec<Row> = r.collect::<Result<_>>().unwrap();
            assert_eq!(back.len(), 2500, "{f:?}");
            for i in [0usize, 1, 6, 2499] {
                assert_eq!(back[i][1].opt(), rows[i][1].opt(), "{f:?} {i}");
                assert_eq!(back[i][0].i64(), Some(i as i64), "{f:?}");
                assert_eq!(back[i][2].f64(), rows[i][2].f64(), "{f:?}");
                assert_eq!(back[i][3].bool(), rows[i][3].bool(), "{f:?}");
            }
        }
    }
    #[test]
    fn encodage_et_types() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.csv");
        std::fs::write(&p, b"nom;age\n\xe9t\xe9;12\nabc;13\n").unwrap();
        let r = open(&p, &Options::default()).unwrap();
        let c = r.columns.clone();
        let rows: Vec<Row> = r.map(|r| r.unwrap()).collect();
        assert_eq!(rows[0][0], Cell::text("été"));
        let t = guess_table(Engine::Postgres, "public", "x", &c, &rows);
        assert_eq!(t.columns.iter().map(|c| c.type_name.as_str()).collect::<Vec<_>>(), ["text", "bigint"]);
        std::fs::write(d.path().join("a.jsonl"), "{\"a\":1}\n{\"b\":{\"c\":2}}\n").unwrap();
        let r: Vec<Row> = open(&d.path().join("a.jsonl"), &Options::default()).unwrap().map(|r| r.unwrap()).collect();
        assert_eq!(r[1][1], Cell::text("{\"c\":2}"));
    }
}
