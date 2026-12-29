//! Exports au fil de l'eau : CSV, JSON, SQL, Excel, XML et Parquet (OUT-01, OUT-02).

use crate::driver::Event;
use crate::*;
use std::io::{BufWriter, Write};
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    #[default]
    Csv,
    Json,
    Sql,
    Excel,
    Xml,
    Parquet,
}

impl Format {
    pub const ALL: [Format; 6] = [Format::Csv, Format::Json, Format::Sql, Format::Excel, Format::Xml, Format::Parquet];
    pub fn label(self) -> &'static str {
        match self {
            Format::Csv => "CSV",
            Format::Json => "JSON",
            Format::Sql => "SQL",
            Format::Excel => "Excel",
            Format::Xml => "XML",
            Format::Parquet => "Parquet",
        }
    }
    pub fn ext(self) -> &'static str {
        match self {
            Format::Csv => "csv",
            Format::Json => "json",
            Format::Sql => "sql",
            Format::Excel => "xlsx",
            Format::Xml => "xml",
            Format::Parquet => "parquet",
        }
    }
    pub fn from_path(p: &Path) -> Option<Format> {
        let e = p.extension()?.to_str()?.to_ascii_lowercase();
        Some(match e.as_str() {
            "csv" | "txt" | "tsv" => Format::Csv,
            "json" | "jsonl" | "ndjson" => Format::Json,
            "sql" | "js" => Format::Sql,
            "xlsx" | "xls" | "xlsb" | "ods" | "xlsm" => Format::Excel,
            "xml" => Format::Xml,
            "parquet" => Format::Parquet,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Options {
    pub format: Format,
    pub delimiter: char,
    pub header: bool,
    /// Texte écrit pour NULL en CSV.
    pub null: String,
    /// Marque UTF-8 en tête, pour qu'Excel lise bien les accents.
    pub bom: bool,
    pub engine: Engine,
    /// Table nommée dans les INSERT, et feuille ou racine ailleurs.
    pub table: String,
    /// Ajoute l'instruction de création (SQL).
    pub ddl: String,
}

impl Default for Options {
    fn default() -> Self {
        Options { format: Format::Csv, delimiter: ',', header: true, null: String::new(), bom: false, engine: Engine::Postgres, table: "export".into(), ddl: String::new() }
    }
}

type Out = BufWriter<std::fs::File>;

enum W {
    Csv(csv::Writer<Out>),
    Text(Out),
    Excel { book: Box<rust_xlsxwriter::Workbook>, sheet: usize, row: u32, path: std::path::PathBuf },
    Parquet { w: Box<parquet::file::writer::SerializedFileWriter<Out>>, buf: Vec<Row> },
}

pub struct Writer {
    w: W,
    o: Options,
    columns: Vec<Column>,
    pub rows: u64,
}

fn io(e: impl std::fmt::Display) -> Error {
    Error::new(ErrKind::Io, e.to_string())
}

const XL_MAX: u32 = 1_048_576;

impl Writer {
    pub fn create(path: &Path, columns: &[Column], o: &Options) -> Result<Writer> {
        let file = || -> Result<Out> { Ok(BufWriter::with_capacity(1 << 16, std::fs::File::create(path)?)) };
        let w = match o.format {
            Format::Csv => {
                let mut f = file()?;
                if o.bom {
                    f.write_all("\u{feff}".as_bytes())?;
                }
                let mut w = csv::WriterBuilder::new().delimiter(u8::try_from(o.delimiter).unwrap_or(b',')).from_writer(f);
                if o.header {
                    w.write_record(columns.iter().map(|c| &c.name)).map_err(io)?;
                }
                W::Csv(w)
            }
            Format::Json => {
                let mut f = file()?;
                f.write_all(b"[")?;
                W::Text(f)
            }
            Format::Sql => {
                let mut f = file()?;
                if !o.ddl.is_empty() {
                    writeln!(f, "{}\n", o.ddl.trim_end())?;
                }
                W::Text(f)
            }
            Format::Xml => {
                let mut f = file()?;
                write!(f, "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<rows table=\"{}\">", quick_xml::escape::escape(&o.table))?;
                W::Text(f)
            }
            Format::Excel => {
                std::fs::File::create(path)?; // signale tout de suite un dossier interdit
                let mut book = Box::new(rust_xlsxwriter::Workbook::new());
                let row = xl_sheet(&mut book, columns, o)?;
                W::Excel { book, sheet: 0, row, path: path.into() }
            }
            Format::Parquet => {
                let props = parquet::file::properties::WriterProperties::builder().set_compression(parquet::basic::Compression::SNAPPY).build();
                W::Parquet { w: Box::new(parquet::file::writer::SerializedFileWriter::new(file()?, pq_schema(columns)?, std::sync::Arc::new(props)).map_err(io)?), buf: vec![] }
            }
        };
        Ok(Writer { w, o: o.clone(), columns: columns.to_vec(), rows: 0 })
    }

    pub fn write(&mut self, rows: &[Row]) -> Result<()> {
        let cols = &self.columns;
        match &mut self.w {
            W::Csv(w) => {
                for r in rows {
                    w.write_record(r.iter().map(|c| c.display().unwrap_or_else(|| self.o.null.clone()))).map_err(io)?;
                }
            }
            W::Text(f) => match self.o.format {
                Format::Json => {
                    for (i, r) in rows.iter().enumerate() {
                        f.write_all(if self.rows + i as u64 == 0 { b"\n  " } else { b",\n  " })?;
                        let o: serde_json::Map<_, _> = cols.iter().zip(r).map(|(c, v)| (c.name.clone(), v.to_json(c.kind))).collect();
                        serde_json::to_writer(&mut *f, &o)?;
                    }
                }
                Format::Xml => {
                    for r in rows {
                        f.write_all(b"\n  <row>")?;
                        for (c, v) in cols.iter().zip(r) {
                            let n = xml_name(&c.name);
                            match v.display() {
                                None => write!(f, "<{n} null=\"true\"/>")?,
                                Some(s) => write!(f, "<{n}>{}</{n}>", quick_xml::escape::escape(xml_clean(&s).as_ref()))?,
                            }
                        }
                        f.write_all(b"</row>")?;
                    }
                }
                _ => {
                    let e = self.o.engine;
                    if e == Engine::Mongo {
                        for r in rows {
                            writeln!(f, "{};", grid::copy(e, &self.o.table, cols, std::slice::from_ref(r), grid::CopyAs::Insert, false))?;
                        }
                    } else {
                        let list = cols.iter().map(|c| e.ident(&c.name)).collect::<Vec<_>>().join(", ");
                        for part in rows.chunks(100) {
                            writeln!(f, "INSERT INTO {} ({list}) VALUES", self.o.table)?;
                            for (i, r) in part.iter().enumerate() {
                                let v = r.iter().zip(cols).map(|(v, c)| e.literal(v, c.kind)).collect::<Vec<_>>().join(", ");
                                writeln!(f, "  ({v}){}", if i + 1 == part.len() { ";" } else { "," })?;
                            }
                        }
                    }
                }
            },
            W::Excel { book, sheet, row, .. } => {
                for r in rows {
                    if *row >= XL_MAX {
                        *row = xl_sheet(book, cols, &self.o)?;
                        *sheet += 1;
                    }
                    let ws = book.worksheet_from_index(*sheet).map_err(io)?;
                    for (i, (v, c)) in r.iter().zip(cols).enumerate() {
                        let i = i as u16;
                        match v {
                            Cell::Null => {}
                            Cell::Bool(b) => drop(ws.write_boolean(*row, i, *b).map_err(io)?),
                            // Au-delà de 15 chiffres, Excel arrondit : on garde le texte.
                            Cell::Int(n) if n.abs() < 1_000_000_000_000_000 => drop(ws.write_number(*row, i, *n as f64).map_err(io)?),
                            Cell::Float(n) if n.is_finite() => drop(ws.write_number(*row, i, *n).map_err(io)?),
                            Cell::Text(s) if c.kind == Kind::Decimal && s.len() < 16 && s.parse::<f64>().is_ok() => drop(ws.write_number(*row, i, s.parse::<f64>().unwrap()).map_err(io)?),
                            v => {
                                let s: String = v.str().chars().take(32_767).collect();
                                ws.write_string(*row, i, s).map_err(io)?;
                            }
                        }
                    }
                    *row += 1;
                }
            }
            W::Parquet { w, buf } => {
                buf.extend_from_slice(rows);
                if buf.len() >= 20_000 {
                    pq_group(w, cols, buf)?;
                    buf.clear();
                }
            }
        }
        self.rows += rows.len() as u64;
        Ok(())
    }

    pub fn finish(self) -> Result<u64> {
        match self.w {
            W::Csv(mut w) => w.flush()?,
            W::Text(mut f) => {
                match self.o.format {
                    Format::Json => f.write_all(b"\n]\n")?,
                    Format::Xml => f.write_all(b"\n</rows>\n")?,
                    _ => {}
                }
                f.flush()?;
            }
            W::Excel { mut book, path, .. } => drop(book.save(path).map_err(io)?),
            W::Parquet { mut w, buf } => {
                if !buf.is_empty() {
                    pq_group(&mut w, &self.columns, &buf)?;
                }
                w.close().map_err(io)?;
            }
        }
        Ok(self.rows)
    }
}

fn xl_sheet(book: &mut rust_xlsxwriter::Workbook, columns: &[Column], o: &Options) -> Result<u32> {
    let bold = rust_xlsxwriter::Format::new().set_bold();
    let ws = book.add_worksheet_with_constant_memory().map_err(io)?;
    if o.header {
        for (i, c) in columns.iter().enumerate() {
            ws.write_string_with_format(0, i as u16, &c.name, &bold).map_err(io)?;
        }
        ws.set_freeze_panes(1, 0).map_err(io)?;
    }
    Ok(o.header as u32)
}

pub fn xml_name(s: &str) -> String {
    let mut n: String = s.chars().map(|c| if c.is_alphanumeric() || matches!(c, '_' | '-' | '.') { c } else { '_' }).collect();
    if !n.starts_with(|c: char| c.is_alphabetic() || c == '_') {
        n.insert(0, '_');
    }
    n
}
/// XML 1.0 interdit la plupart des caractères de contrôle.
fn xml_clean(s: &str) -> std::borrow::Cow<'_, str> {
    let bad = |c: char| c < ' ' && !matches!(c, '\t' | '\n' | '\r');
    if s.contains(bad) {
        s.replace(bad, "\u{fffd}").into()
    } else {
        s.into()
    }
}

fn pq_schema(columns: &[Column]) -> Result<parquet::schema::types::TypePtr> {
    use parquet::basic::{ConvertedType, Repetition, Type as P};
    use parquet::schema::types::Type;
    let mut f = vec![];
    for c in columns {
        let (p, conv) = match c.kind {
            Kind::Int => (P::INT64, ConvertedType::NONE),
            Kind::Float => (P::DOUBLE, ConvertedType::NONE),
            Kind::Bool => (P::BOOLEAN, ConvertedType::NONE),
            Kind::Binary => (P::BYTE_ARRAY, ConvertedType::NONE),
            _ => (P::BYTE_ARRAY, ConvertedType::UTF8),
        };
        f.push(std::sync::Arc::new(Type::primitive_type_builder(&c.name, p).with_repetition(Repetition::OPTIONAL).with_converted_type(conv).build().map_err(io)?));
    }
    Ok(std::sync::Arc::new(Type::group_type_builder("schema").with_fields(f).build().map_err(io)?))
}

fn pq_group(w: &mut parquet::file::writer::SerializedFileWriter<Out>, columns: &[Column], rows: &[Row]) -> Result<()> {
    use parquet::data_type::*;
    let mut g = w.next_row_group().map_err(io)?;
    for (i, c) in columns.iter().enumerate() {
        let cell = |r: &Row| r.get(i).cloned().unwrap_or_default();
        let mut cw = g.next_column().map_err(io)?.ok_or_else(|| io("parquet"))?;
        macro_rules! put {
            ($t:ty, $f:expr) => {{
                let f = $f;
                let v: Vec<Option<_>> = rows.iter().map(|r| f(cell(r))).collect();
                let def: Vec<i16> = v.iter().map(|x| x.is_some() as i16).collect();
                let vals: Vec<_> = v.into_iter().flatten().collect();
                cw.typed::<$t>().write_batch(&vals, Some(&def), None).map_err(io)?;
            }};
        }
        match c.kind {
            Kind::Int => put!(Int64Type, |c: Cell| c.i64()),
            Kind::Float => put!(DoubleType, |c: Cell| c.f64()),
            Kind::Bool => put!(BoolType, |c: Cell| (!c.is_null()).then(|| c.bool())),
            Kind::Binary => put!(ByteArrayType, |c: Cell| match c { Cell::Bytes(b) => Some(ByteArray::from(b)), c => c.display().map(|s| ByteArray::from(s.into_bytes())) }),
            _ => put!(ByteArrayType, |c: Cell| c.display().map(|s| ByteArray::from(s.into_bytes()))),
        }
        cw.close().map_err(io)?;
    }
    g.close().map_err(io)?;
    Ok(())
}

/// Exporte un résultat déjà lu.
pub fn result(r: &crate::result::ResultSet, path: &Path, o: &Options, progress: &(dyn Fn(u64) + Send + Sync), cancel: &CancellationToken) -> Result<u64> {
    let mut w = Writer::create(path, &r.columns(), o)?;
    r.for_each(&mut |rows| {
        if cancel.is_cancelled() {
            return Err(Error::cancelled());
        }
        w.write(rows)?;
        progress(w.rows);
        Ok(())
    })?;
    w.finish()
}

/// Exporte une requête sans garder ses lignes en mémoire.
pub async fn query(c: &mut dyn driver::Conn, engine: Engine, q: &Query, path: &Path, o: &Options, progress: &(dyn Fn(u64) + Send + Sync), cancel: &CancellationToken) -> Result<u64> {
    if engine == Engine::Mongo {
        // Les champs ne sont connus qu'après lecture : passage par un résultat sur disque.
        let set = std::sync::Mutex::new(None);
        c.run(q, &mut |e| {
            let mut g = set.lock().unwrap();
            match e {
                Event::Columns(c) => *g = Some(crate::result::ResultSet::new("", c)),
                Event::Rows(r) => {
                    if let Some(s) = g.as_ref() {
                        s.push(&r)?;
                    }
                }
                _ => {}
            }
            Ok(())
        }, cancel).await?;
        let s = set.into_inner().unwrap().unwrap_or_default();
        return result(&s, path, o, progress, cancel);
    }
    let mut w: Option<Writer> = None;
    let mut sets = 0;
    c.run(q, &mut |e| {
        match e {
            Event::Columns(c) => {
                sets += 1;
                if sets == 1 {
                    w = Some(Writer::create(path, &c, o)?);
                }
            }
            Event::Rows(r) if sets == 1 => {
                if let Some(w) = &mut w {
                    w.write(&r)?;
                    progress(w.rows);
                }
            }
            _ => {}
        }
        Ok(())
    }, cancel).await?;
    match w {
        Some(w) => w.finish(),
        None => Err(Error::invalid(tr("La requête ne renvoie aucune ligne à exporter", "The query returns no rows to export"))),
    }
}

/// Exporte une table entière.
pub async fn table(s: &Session, t: &TableRef, path: &Path, o: &Options, progress: &(dyn Fn(u64) + Send + Sync), cancel: &CancellationToken) -> Result<u64> {
    let e = s.engine();
    let mut c = s.connect(&t.db).await?;
    let q = if e == Engine::Mongo { format!("db.getCollection({}).find({{}})", serde_json::Value::String(t.name.clone())) } else { format!("SELECT * FROM {}", e.full(t)) };
    query(&mut *c, e, &q.into(), path, o, progress, cancel).await
}
