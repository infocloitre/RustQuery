//! Analyse lexicale tolérante, commune aux quatre moteurs. Elle accepte le SQL
//! incomplet pendant la frappe et sert au découpage, aux paramètres, à la
//! complétion, aux garde-fous et au compactage.

use crate::Engine;
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tok {
    Word,
    Quoted,
    Str,
    Num,
    Op,
    Param,
    Comment,
    Space,
}

#[derive(Clone, Copy, Debug)]
pub struct Token {
    pub kind: Tok,
    pub start: usize,
    pub end: usize,
}

impl Token {
    pub fn text<'a>(&self, src: &'a str) -> &'a str {
        &src[self.start..self.end]
    }
    pub fn is(&self, src: &str, word: &str) -> bool {
        matches!(self.kind, Tok::Word | Tok::Op) && self.text(src).eq_ignore_ascii_case(word)
    }
    /// Nom d'identifiant sans ses délimiteurs.
    pub fn ident(&self, src: &str) -> Option<String> {
        let t = self.text(src);
        match self.kind {
            Tok::Word => Some(t.to_string()),
            Tok::Quoted => {
                let mut it = t.chars();
                let open = it.next()?;
                let close = if open == '[' { ']' } else { open };
                let inner = &t[1..];
                let inner = inner.strip_suffix(close).unwrap_or(inner);
                Some(inner.replace(&format!("{close}{close}"), &close.to_string()))
            }
            _ => None,
        }
    }
}

fn is_word_start(c: char) -> bool {
    c.is_alphabetic() || c == '_' || c == '@' || c == '#'
}
fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$' || c == '@' || c == '#'
}

pub fn lex(src: &str, engine: Engine) -> Vec<Token> {
    let b = src.as_bytes();
    let n = b.len();
    let mut out = Vec::new();
    let mut i = 0;
    let at = |i: usize| b.get(i).copied().unwrap_or(0);
    while i < n {
        let start = i;
        let c = src[i..].chars().next().unwrap();
        let kind = if c.is_whitespace() {
            while i < n {
                let c = src[i..].chars().next().unwrap();
                if !c.is_whitespace() {
                    break;
                }
                i += c.len_utf8();
            }
            Tok::Space
        } else if (c == '-' && at(i + 1) == b'-')
            || (c == '#' && engine == Engine::MySql)
            || (c == '/' && at(i + 1) == b'/' && engine == Engine::Mongo)
        {
            i = src[i..].find('\n').map_or(n, |p| i + p);
            Tok::Comment
        } else if c == '/' && at(i + 1) == b'*' {
            let nested = matches!(engine, Engine::Postgres | Engine::SqlServer);
            let mut depth = 1;
            i += 2;
            while i < n && depth > 0 {
                if at(i) == b'*' && at(i + 1) == b'/' {
                    depth -= 1;
                    i += 2;
                } else if nested && at(i) == b'/' && at(i + 1) == b'*' {
                    depth += 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            i = i.min(n);
            Tok::Comment
        } else if c == '\'' || c == '"' || c == '`' {
            let string = c == '\'' || (c == '"' && matches!(engine, Engine::MySql | Engine::Mongo)) || (c == '`' && engine == Engine::Mongo);
            // E'…' : le préfixe a été lu comme un mot.
            let pg_e = c == '\''
                && out.last().is_some_and(|t: &Token| t.kind == Tok::Word && t.end == i && t.text(src).eq_ignore_ascii_case("e"));
            let esc = string && (matches!(engine, Engine::MySql | Engine::Mongo) || pg_e);
            i += 1;
            while i < n {
                if esc && at(i) == b'\\' {
                    i += 2;
                } else if at(i) == c as u8 {
                    if at(i + 1) == c as u8 && engine != Engine::Mongo {
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            i = i.min(n);
            while !src.is_char_boundary(i) {
                i += 1;
            }
            if string {
                Tok::Str
            } else {
                Tok::Quoted
            }
        } else if c == '[' && engine == Engine::SqlServer {
            i += 1;
            while i < n {
                if at(i) == b']' {
                    if at(i + 1) == b']' {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                i += 1;
            }
            Tok::Quoted
        } else if c == '$' && engine == Engine::Postgres && dollar_tag(&src[i..]).is_some() {
            let tag = dollar_tag(&src[i..]).unwrap();
            i += tag.len();
            i = src[i..].find(tag).map_or(n, |p| i + p + tag.len());
            Tok::Str
        } else if c.is_ascii_digit() || (c == '.' && at(i + 1).is_ascii_digit()) {
            i += 1;
            while i < n && (at(i).is_ascii_alphanumeric() || at(i) == b'.' || ((at(i) == b'-' || at(i) == b'+') && matches!(at(i - 1), b'e' | b'E') && !src[start..i].starts_with("0x"))) {
                i += 1;
            }
            Tok::Num
        } else if c == ':' && engine != Engine::Mongo {
            let prev_ok = start == 0 || !matches!(at(start - 1), b':' | b')' | b']') && !(at(start - 1) as char).is_ascii_alphanumeric();
            if prev_ok && (at(i + 1).is_ascii_alphabetic() || at(i + 1) == b'_') {
                i += 1;
                while i < n && (at(i).is_ascii_alphanumeric() || at(i) == b'_') {
                    i += 1;
                }
                Tok::Param
            } else {
                i += if at(i + 1) == b':' { 2 } else { 1 };
                Tok::Op
            }
        } else if is_word_start(c) || (c == '$' && engine == Engine::Mongo) {
            i += c.len_utf8();
            while i < n {
                let c = src[i..].chars().next().unwrap();
                if !is_word(c) {
                    break;
                }
                i += c.len_utf8();
            }
            Tok::Word
        } else {
            i += c.len_utf8();
            let two = src.get(start..start + 2).unwrap_or("");
            if matches!(two, "<=" | ">=" | "<>" | "!=" | "||" | "->" | "&&") {
                i = start + 2;
                if matches!(src.get(start..start + 3), Some("->>") | Some("<=>")) {
                    i += 1;
                }
            }
            Tok::Op
        };
        out.push(Token { kind, start, end: i });
    }
    out
}

fn dollar_tag(s: &str) -> Option<&str> {
    let end = s[1..].find('$')? + 1;
    let tag = &s[1..end];
    (tag.chars().all(|c| c.is_alphanumeric() || c == '_') && !tag.starts_with(|c: char| c.is_ascii_digit())).then(|| &s[..=end])
}

/// Jetons utiles : sans espaces ni commentaires.
pub fn significant(src: &str, engine: Engine) -> Vec<Token> {
    // `/*!40101 … */` : commentaire pour les autres, instruction pour MySQL.
    lex(src, engine).into_iter().filter(|t| t.kind != Tok::Space && (t.kind != Tok::Comment || (engine == Engine::MySql && t.text(src).starts_with("/*!")))).collect()
}

/// Découpe un script en instructions. SQL Server est découpé aux `GO` ; les
/// autres moteurs aux `;` de premier niveau (`DELIMITER` compris pour MySQL).
pub fn split(src: &str, engine: Engine) -> Vec<Range<usize>> {
    let mut s = Splitter::new(engine);
    let mut out = Vec::new();
    s.feed(src, true, &mut |r| out.push(r));
    out
}

/// Découpe incrémentale, utilisable sur un fichier lu par morceaux (OUT-04).
pub struct Splitter {
    engine: Engine,
    delimiter: String,
}

impl Splitter {
    pub fn new(engine: Engine) -> Self {
        Splitter { engine, delimiter: ";".into() }
    }

    /// Émet les instructions complètes de `src` et renvoie l'octet à partir
    /// duquel le texte n'est pas terminé (tout est émis si `last`).
    pub fn feed(&mut self, src: &str, last: bool, emit: &mut dyn FnMut(Range<usize>)) -> usize {
        let toks = lex(src, self.engine);
        let mut start = 0;
        let mut push = |from: usize, to: usize| {
            if significant(&src[from..to], self.engine).is_empty() {
                return;
            }
            let t = &src[from..to];
            let lead = t.len() - t.trim_start().len();
            emit(from + lead..from + t.trim_end().len());
        };
        let line_start = |p: usize| src[..p].rfind('\n').map_or(0, |x| x + 1);
        let mut first: Vec<String> = Vec::new();
        let mut depth = 0i32;
        let mut blocks = 0i32;
        let mut k = 0;
        while k < toks.len() {
            let t = toks[k];
            let text = t.text(src);
            // Un jeton collé à la fin du morceau peut être tronqué.
            if !last && t.end == src.len() {
                break;
            }
            match self.engine {
                Engine::SqlServer => {
                    if t.kind == Tok::Word && text.eq_ignore_ascii_case("go") {
                        let ls = line_start(t.start);
                        let le = src[t.end..].find('\n').map(|p| t.end + p);
                        if le.is_none() && !last {
                            break;
                        }
                        let le = le.unwrap_or(src.len());
                        let rest = src[t.end..le].trim();
                        if src[ls..t.start].trim().is_empty() && (rest.is_empty() || rest.parse::<u32>().is_ok()) {
                            for _ in 0..rest.parse::<u32>().unwrap_or(1).min(1000) {
                                push(start, ls.max(start));
                            }
                            start = le;
                            while k < toks.len() && toks[k].start < le {
                                k += 1;
                            }
                            continue;
                        }
                    }
                }
                Engine::Mongo => {
                    if t.kind == Tok::Op {
                        match text {
                            "(" | "{" | "[" => depth += 1,
                            ")" | "}" | "]" => depth -= 1,
                            ";" if depth <= 0 => {
                                push(start, t.start);
                                start = t.end;
                            }
                            _ => {}
                        }
                    }
                    // Une nouvelle ligne qui commence par db./show/use/{ ouvre une commande.
                    if t.kind == Tok::Space && text.contains('\n') && depth <= 0 {
                        let next = src[t.end..].trim_start();
                        if next.starts_with("db.") || next.starts_with("show ") || next.starts_with("use ") || next.starts_with('{') {
                            push(start, t.start);
                            start = t.end;
                        }
                    }
                }
                _ => {
                    if self.engine == Engine::MySql && t.kind == Tok::Word && text.eq_ignore_ascii_case("delimiter") && first.is_empty() {
                        let Some(le) = src[t.end..].find('\n').map(|p| t.end + p).or(last.then_some(src.len())) else { break };
                        let d = src[t.end..le].trim();
                        if !d.is_empty() {
                            self.delimiter = d.to_string();
                        }
                        start = le;
                        while k < toks.len() && toks[k].start < le {
                            k += 1;
                        }
                        continue;
                    }
                    if self.delimiter != ";" {
                        if !matches!(t.kind, Tok::Str | Tok::Quoted | Tok::Comment) && src[t.start..].starts_with(&self.delimiter) {
                            push(start, t.start);
                            start = t.start + self.delimiter.len();
                            first.clear();
                            while k < toks.len() && toks[k].start < start {
                                k += 1;
                            }
                            continue;
                        }
                    } else if t.kind == Tok::Op && text == ";" && blocks <= 0 {
                        push(start, t.start);
                        start = t.end;
                        first.clear();
                        blocks = 0;
                    } else if t.kind == Tok::Word {
                        let up = text.to_ascii_uppercase();
                        let routine = first.first().is_some_and(|w| w == "CREATE" || w == "ALTER")
                            && first.iter().any(|w| matches!(w.as_str(), "PROCEDURE" | "FUNCTION" | "TRIGGER" | "EVENT"));
                        if routine {
                            let prev = toks[..k].iter().rev().find(|t| !matches!(t.kind, Tok::Space | Tok::Comment));
                            let after_end = prev.is_some_and(|p| p.is(src, "END"));
                            match up.as_str() {
                                "BEGIN" | "CASE" if !after_end => blocks += 1,
                                "IF" | "LOOP" | "WHILE" | "REPEAT" if after_end => blocks += 1, // END IF : annule le END
                                "END" => blocks -= 1,
                                _ => {}
                            }
                        }
                        if first.len() < 12 {
                            first.push(up);
                        }
                    }
                }
            }
            k += 1;
        }
        if last {
            push(start, src.len());
            src.len()
        } else {
            start
        }
    }
}

/// Instruction placée sous le curseur.
pub fn statement_at(src: &str, engine: Engine, cursor: usize) -> Option<Range<usize>> {
    let mut parts = split(src, engine);
    if engine == Engine::SqlServer {
        // Dans un lot, chaque `;` sépare, sauf si le lot contient un bloc.
        parts = parts
            .into_iter()
            .flat_map(|r| {
                let sub = &src[r.clone()];
                let toks = significant(sub, engine);
                let block = toks.iter().any(|t| ["BEGIN", "PROCEDURE", "PROC", "FUNCTION", "TRIGGER", "DECLARE"].iter().any(|w| t.is(sub, w)));
                if block {
                    return vec![r];
                }
                let mut v = Vec::new();
                let mut s = 0;
                for t in &toks {
                    if t.kind == Tok::Op && t.text(sub) == ";" {
                        v.push(r.start + s..r.start + t.start);
                        s = t.end;
                    }
                }
                v.push(r.start + s..r.end);
                v.retain(|x| !significant(&src[x.clone()], engine).is_empty());
                v.into_iter()
                    .map(|x| {
                        let t = &src[x.clone()];
                        x.start + (t.len() - t.trim_start().len())..x.end
                    })
                    .collect()
            })
            .collect();
    }
    parts.iter().find(|r| cursor >= r.start && cursor <= r.end + 1).or_else(|| parts.iter().rev().find(|r| r.end <= cursor)).or(parts.first()).cloned()
}

/// Noms des paramètres `:nom`, dans l'ordre d'apparition et sans doublon.
pub fn params(src: &str, engine: Engine) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    for t in lex(src, engine).iter().filter(|t| t.kind == Tok::Param) {
        let n = t.text(src)[1..].to_string();
        if !v.contains(&n) {
            v.push(n);
        }
    }
    v
}

/// Remplace chaque `:nom` par le texte fourni.
pub fn replace_params(src: &str, engine: Engine, mut f: impl FnMut(&str) -> String) -> String {
    let mut out = String::with_capacity(src.len());
    for t in lex(src, engine) {
        if t.kind == Tok::Param {
            out.push_str(&f(&t.text(src)[1..]));
        } else {
            out.push_str(t.text(src));
        }
    }
    out
}

/// Compacte le SQL sur une ligne, sans commentaires (REQ-07).
pub fn compact(src: &str, engine: Engine) -> String {
    let mut out = String::new();
    let mut gap = false;
    for t in lex(src, engine) {
        match t.kind {
            Tok::Space | Tok::Comment => gap = true,
            _ => {
                let x = t.text(src);
                if engine == Engine::SqlServer && t.is(src, "GO") {
                    out.push_str("\nGO\n");
                    gap = false;
                    continue;
                }
                if gap && !out.is_empty() && !out.ends_with(['(', '\n']) && !matches!(x, ")" | "," | ";") {
                    out.push(' ');
                }
                gap = false;
                out.push_str(x);
            }
        }
    }
    out
}

/// Met en forme le SQL (REQ-07).
pub fn format(src: &str, engine: Engine) -> String {
    if engine == Engine::Mongo {
        return crate::mongo_lang::format(src);
    }
    let opt = sqlformat::FormatOptions { uppercase: Some(true), lines_between_queries: 2, ..Default::default() };
    let one = |s: &str| {
        // Les corps `$$…$$`, `[noms]` et paramètres sont masqués : le formateur ne les connaît pas tous.
        let mut keep: Vec<String> = Vec::new();
        let mut masked = String::new();
        for t in lex(s, engine) {
            let x = t.text(s);
            if matches!(t.kind, Tok::Quoted | Tok::Param) || (t.kind == Tok::Str && (x.starts_with('$') || x.contains('\n'))) || (t.kind == Tok::Word && x.starts_with(['@', '#'])) {
                masked.push_str(&format!("rqx{}xqr", keep.len()));
                keep.push(x.to_string());
            } else {
                masked.push_str(x);
            }
        }
        let mut f = sqlformat::format(&masked, &sqlformat::QueryParams::None, &opt);
        for (i, k) in keep.iter().enumerate() {
            f = f.replace(&format!("rqx{i}xqr"), k).replace(&format!("RQX{i}XQR"), k);
        }
        f
    };
    let parts = split(src, engine);
    let sep = if engine == Engine::SqlServer { "\nGO\n" } else { ";\n\n" };
    let mut out = parts.iter().map(|r| one(&src[r.clone()])).collect::<Vec<_>>().join(sep);
    if src.trim_end().ends_with(';') && !out.trim_end().ends_with(';') {
        out.push(';');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sp(s: &str, e: Engine) -> Vec<&str> {
        split(s, e).into_iter().map(|r| &s[r]).collect()
    }
    #[test]
    fn decoupe() {
        assert_eq!(sp("select ';' ; -- a;b\n select $x$ ; $x$;", Engine::Postgres).len(), 2);
        assert_eq!(sp("select 1\nGO\nselect 2\ngo\n", Engine::SqlServer), ["select 1", "select 2"]);
        assert_eq!(sp("DELIMITER //\ncreate procedure p() begin select 1; end//\nDELIMITER ;\nselect 2;", Engine::MySql).len(), 2);
        assert_eq!(sp("create procedure p() begin if 1 then select 1; end if; end; select 2", Engine::MySql).len(), 2);
        assert_eq!(sp("db.a.find({x:1})\n  .limit(2)\ndb.b.drop()", Engine::Mongo).len(), 2);
    }
    #[test]
    fn parametres() {
        assert_eq!(params("select a::int, x[1:n], ':no' from t where v = :ville and w=:ville", Engine::Postgres), ["ville"]);
    }
    #[test]
    fn curseur() {
        let s = "select 1;\nselect 2;";
        assert_eq!(&s[statement_at(s, Engine::Postgres, 12).unwrap()], "select 2");
        let s = "select 1; select 2\ngo\nselect 3";
        assert_eq!(&s[statement_at(s, Engine::SqlServer, 12).unwrap()], "select 2");
    }
    #[test]
    fn mise_en_forme() {
        let f = format("select a,b from [ma table] where x=:v and y=@z", Engine::SqlServer);
        assert!(f.contains("SELECT") && f.contains("[ma table]") && f.contains(":v") && f.contains("@z"), "{f}");
        assert_eq!(compact("select  a -- x\n , b\nfrom t", Engine::Postgres), "select a, b from t");
    }
    #[test]
    fn unicode() {
        lex("sélect 'é' « x » é", Engine::MySql);
        lex("'é\\", Engine::MySql);
    }
}
