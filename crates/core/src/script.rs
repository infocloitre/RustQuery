//! Exécution d'un fichier SQL de toute taille, sans le charger en mémoire (OUT-04).

use crate::driver::Conn;
use crate::*;
use std::io::Read;
use std::path::Path;

#[derive(Clone, Debug)]
pub struct Options {
    /// Tout dans une transaction : rien n'est gardé si une instruction échoue.
    pub transaction: bool,
    pub stop_on_error: bool,
}
impl Default for Options {
    fn default() -> Self {
        Options { transaction: false, stop_on_error: true }
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Report {
    pub done: u64,
    pub affected: u64,
    pub bytes: u64,
    pub size: u64,
    /// Ligne du fichier, message, début de l'instruction.
    pub errors: Vec<(u64, String, String)>,
}

/// Morceau de fichier à exécuter.
enum Piece {
    Sql(u64, String),
    /// Données d'un `COPY … FROM stdin` de pg_dump, converties en INSERT.
    Copy(u64, String),
}

/// Lit le fichier et envoie les instructions une à une.
fn read(path: std::path::PathBuf, e: Engine, tx: tokio::sync::mpsc::Sender<Result<(Piece, u64)>>) -> Result<()> {
    let mut r = import::open_text(&path, "")?;
    let mut sp = lexer::Splitter::new(e);
    let mut buf = String::new();
    let mut line = 1u64;
    let mut bytes = 0u64;
    let mut pending: Vec<u8> = vec![];
    let mut want = 1usize << 18;
    let mut eof = false;
    let mut copy: Option<String> = None;
    let send = |p: Piece, bytes: u64| tx.blocking_send(Ok((p, bytes))).map_err(|_| Error::cancelled());
    loop {
        if !eof {
            let old = pending.len();
            pending.resize(old + want, 0);
            let mut n = old;
            while n < pending.len() {
                match r.read(&mut pending[n..])? {
                    0 => {
                        eof = true;
                        break;
                    }
                    k => n += k,
                }
            }
            bytes += (n - old) as u64;
            pending.truncate(n);
            let ok = match std::str::from_utf8(&pending) {
                Ok(_) => n,
                Err(e) => e.valid_up_to(),
            };
            buf.push_str(std::str::from_utf8(&pending[..ok]).unwrap());
            pending.drain(..ok);
        }
        let mut progress = false;
        loop {
            if let Some(head) = &copy {
                // Lignes de données jusqu'à « \. ».
                let mut rows = vec![];
                let mut at = 0;
                let mut end = false;
                while let Some(k) = buf[at..].find('\n') {
                    let l = buf[at..at + k].trim_end_matches('\r');
                    at += k + 1;
                    if l == "\\." {
                        end = true;
                        break;
                    }
                    rows.push(format!("({})", l.split('\t').map(copy_value).collect::<Vec<_>>().join(", ")));
                    if rows.len() == 500 {
                        break;
                    }
                }
                if at == 0 {
                    break;
                }
                progress = true;
                let n = buf[..at].matches('\n').count() as u64;
                if !rows.is_empty() {
                    send(Piece::Copy(line, format!("{head} VALUES {}", rows.join(", "))), bytes)?;
                }
                line += n;
                buf.drain(..at);
                if end {
                    copy = None;
                }
                continue;
            }
            let mut ranges = vec![];
            let mut rest = sp.feed(&buf, eof, &mut |r| ranges.push(r));
            let mut pos = 0;
            for r in ranges {
                line += buf[pos..r.start].matches('\n').count() as u64;
                pos = r.start;
                let mut t = &buf[r.clone()];
                // Commandes propres à psql (\connect, \restrict…) : sans objet ici.
                while e == Engine::Postgres && t.starts_with('\\') {
                    t = t.split_once('\n').map(|x| x.1.trim_start()).unwrap_or("");
                }
                if t.is_empty() {
                    continue;
                }
                progress = true;
                if e == Engine::Postgres && t.len() > 5 && t.is_char_boundary(5) && t[..5].eq_ignore_ascii_case("copy ") && t.trim_end_matches(';').trim_end().to_ascii_lowercase().ends_with("from stdin") {
                    let body = t[5..].trim_end_matches(';').trim_end();
                    copy = Some(format!("INSERT INTO {}", body[..body.len() - "from stdin".len()].trim_end()));
                    let after = buf[r.end..].find('\n').map_or(buf.len(), |k| r.end + k + 1);
                    line += buf[pos..after].matches('\n').count() as u64;
                    pos = after;
                    rest = after;
                    break;
                }
                send(Piece::Sql(line, t.to_string()), bytes)?;
            }
            line += buf[pos..rest.max(pos)].matches('\n').count() as u64;
            buf.drain(..rest.max(pos));
            if copy.is_none() {
                break;
            }
        }
        if eof {
            return Ok(());
        }
        // Instruction plus grande que le tampon : on lit plus à la fois.
        want = if progress { 1 << 18 } else { (want * 2).min(1 << 26) };
    }
}

fn copy_value(s: &str) -> String {
    if s == "\\N" {
        return "NULL".into();
    }
    let mut o = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            o.push(c);
            continue;
        }
        match it.next() {
            Some('n') => o.push('\n'),
            Some('t') => o.push('\t'),
            Some('r') => o.push('\r'),
            Some('b') => o.push('\u{8}'),
            Some('f') => o.push('\u{c}'),
            Some('v') => o.push('\u{b}'),
            Some(c) => o.push(c),
            None => {}
        }
    }
    Engine::Postgres.string(&o)
}

pub async fn run(s: &Session, db: &str, path: &Path, o: &Options, progress: &(dyn Fn(&Report) + Send + Sync), cancel: &CancellationToken) -> Result<Report> {
    s.writable()?;
    let mut c = s.connect(db).await?;
    run_on(&mut *c, s.engine(), path, o, progress, cancel).await
}

pub async fn run_on(c: &mut dyn Conn, e: Engine, path: &Path, o: &Options, progress: &(dyn Fn(&Report) + Send + Sync), cancel: &CancellationToken) -> Result<Report> {
    let mut rep = Report { size: std::fs::metadata(path)?.len(), ..Default::default() };
    let (tx, mut rx) = tokio::sync::mpsc::channel(32);
    let p = path.to_path_buf();
    let t2 = tx.clone();
    tokio::task::spawn_blocking(move || {
        if let Err(x) = read(p, e, t2) {
            let _ = tx.blocking_send(Err(x));
        }
    });
    let tran = o.transaction && o.stop_on_error;
    if tran {
        c.begin().await?;
    }
    let mut last = std::time::Instant::now();
    let r = async {
        while let Some(p) = rx.recv().await {
            let (p, bytes) = p?;
            let (line, sql) = match p {
                Piece::Sql(l, s) | Piece::Copy(l, s) => (l, s),
            };
            let mut n = 0;
            let q: Query = sql.into();
            match c.run(&q, &mut |e| { if let driver::Event::Done(Some(x)) = e { n += x } Ok(()) }, cancel).await {
                Ok(()) => {
                    rep.done += 1;
                    rep.affected += n;
                }
                Err(x) if x.kind == ErrKind::Cancelled || x.kind == ErrKind::Network => return Err(x),
                Err(x) => {
                    let at = line + x.position.map_or(0, |p| q.sql.get(..p).map_or(0, |s| s.matches('\n').count() as u64));
                    rep.errors.push((at, x.message.clone(), q.sql.chars().take(200).collect()));
                    if o.stop_on_error {
                        return Err(Error { message: format!("{} {at} : {}", tr("Ligne", "Line"), x.message), position: None, ..x });
                    }
                    if rep.errors.len() > 10_000 {
                        return Err(Error::invalid(tr("Plus de 10 000 erreurs : arrêt", "More than 10,000 errors: stopped")));
                    }
                }
            }
            rep.bytes = bytes;
            if last.elapsed().as_millis() > 100 {
                last = std::time::Instant::now();
                progress(&rep);
            }
        }
        Ok(())
    }
    .await;
    drop(rx);
    match r {
        Ok(()) => {
            if tran {
                c.commit().await?;
            }
        }
        Err(x) => {
            if tran {
                let _ = c.rollback().await;
            }
            return Err(x);
        }
    }
    rep.bytes = rep.size;
    progress(&rep);
    Ok(rep)
}
