//! Assistant par intelligence artificielle : désactivé d'origine, local ou distant (AST-11).
//! N'envoie que la structure. Les valeurs écrites dans le SQL sont masquées, sauf accord (SEC-05).

use crate::*;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    #[default]
    Off,
    /// Ollama, sur cette machine ou le réseau local.
    Ollama,
    /// Tout service au format OpenAI `/v1/chat/completions`.
    OpenAi,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub provider: Provider,
    pub url: String,
    pub model: String,
    /// Accord pour envoyer aussi les valeurs présentes dans les requêtes et les messages d'erreur.
    pub allow_values: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config { provider: Provider::Off, url: "http://localhost:11434".into(), model: String::new(), allow_values: false }
    }
}

impl Config {
    /// L'adresse désigne cette machine : rien ne sort.
    pub fn local(&self) -> bool {
        url::Url::parse(&self.url).ok().and_then(|u| u.host_str().map(|h| matches!(h, "localhost" | "127.0.0.1" | "[::1]"))).unwrap_or(false)
    }
}

#[derive(Clone, Debug)]
pub enum Task {
    /// Phrase vers requête.
    Generate(String),
    Explain(String),
    /// Requête et message d'erreur.
    Fix(String, String),
    /// Vers un autre moteur.
    Convert(String, Engine),
}

/// Demande prête, montrée telle quelle à l'utilisateur s'il le souhaite.
#[derive(Clone, Debug)]
pub struct Prompt {
    pub system: String,
    pub user: String,
    masked: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Answer {
    pub text: String,
    /// Première requête trouvée dans la réponse.
    pub sql: Option<String>,
}

/// Structure utile à la demande : les tables citées d'abord, sans dépasser `max` caractères.
pub fn structure(cat: &complete::Catalog, about: &str, max: usize) -> String {
    let e = cat.engine;
    let low = about.to_lowercase();
    let words: Vec<&str> = low.split(|c: char| !c.is_alphanumeric() && c != '_').filter(|w| w.len() > 2).collect();
    let mut v: Vec<(i32, String, &TableDef)> = cat
        .all_tables()
        .map(|t| {
            let n = t.name.to_lowercase();
            let hit = |s: &str| words.iter().filter(|w| s.contains(*w) || w.trim_end_matches('s').len() > 3 && s.contains(w.trim_end_matches('s'))).count() as i32;
            (hit(&n) * 10 + t.columns.iter().map(|c| hit(&c.name.to_lowercase())).sum::<i32>(), n, t)
        })
        .collect();
    v.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut s = String::new();
    for (_, _, t) in v {
        let cols: Vec<String> = t.columns.iter().map(|c| format!("{} {}{}", c.name, c.type_name, if t.primary_key.contains(&c.name) { " PK" } else if c.nullable { "" } else { " NOT NULL" })).collect();
        let fks: Vec<String> = t.foreign_keys.iter().map(|f| format!("FK ({}) -> {} ({})", f.columns.join(", "), f.ref_table, f.ref_columns.join(", "))).collect();
        let l = format!("{} ({})\n", if t.schema == cat.schema || !e.has_schemas() { t.name.clone() } else { format!("{}.{}", t.schema, t.name) }, cols.into_iter().chain(fks).collect::<Vec<_>>().join(", "));
        if s.len() + l.len() > max {
            break;
        }
        s += &l;
    }
    s
}

/// Remplace les valeurs écrites par des repères ; la réponse les retrouvera.
fn hide(e: Engine, src: &str, masked: &mut Vec<String>) -> String {
    let mut o = String::with_capacity(src.len());
    for t in lexer::lex(src, e) {
        let x = t.text(src);
        let value = t.kind == lexer::Tok::Str || (t.kind == lexer::Tok::Num && x.len() > 2);
        if !value && t.kind != lexer::Tok::Comment {
            o.push_str(x);
        } else if value {
            let i = masked.iter().position(|m| m == x).unwrap_or_else(|| {
                masked.push(x.into());
                masked.len() - 1
            });
            o.push_str(&format!("'VALEUR_{}'", i + 1));
        }
    }
    o
}

pub fn prompt(cfg: &Config, cat: &complete::Catalog, t: &Task) -> Prompt {
    let e = cat.engine;
    let mut masked = vec![];
    let mut sql = |s: &str| if cfg.allow_values { s.to_string() } else { hide(e, s, &mut masked) };
    let lang = tr("Réponds en français.", "Answer in English.");
    let what = if e == Engine::Mongo { "commande mongosh" } else { "requête SQL" };
    let (about, user) = match t {
        Task::Generate(q) => (q.clone(), format!("Écris une {what} pour cette demande : {q}\nDonne la requête dans un bloc ```sql, puis une phrase d'explication.")),
        Task::Explain(s) => (s.clone(), format!("Explique simplement, étape par étape, ce que fait cette {what} :\n```sql\n{}\n```", sql(s))),
        Task::Fix(s, err) => {
            let err = if cfg.allow_values { err.clone() } else { scrub(err, s) };
            (s.clone(), format!("Cette {what} échoue.\n```sql\n{}\n```\nErreur : {err}\nDonne la requête corrigée dans un bloc ```sql, puis la cause en une phrase.", sql(s)))
        }
        Task::Convert(s, to) => (s.clone(), format!("Convertis cette {what} de {} vers {}. Donne-la dans un bloc ```sql, puis signale ce qui change.\n```sql\n{}\n```", e.label(), to.label(), sql(s))),
    };
    let system = format!("Tu es l'assistant d'un client de base de données. Moteur : {}. Utilise seulement les tables et colonnes ci-dessous. Garde tels quels les repères 'VALEUR_n'. {lang}\n\nStructure :\n{}", e.label(), structure(cat, &about, 24_000));
    Prompt { system, user, masked }
}

/// Retire d'un message d'erreur les valeurs entre guillemets qui ne viennent pas de la requête.
fn scrub(err: &str, sql: &str) -> String {
    let rx = regex::Regex::new(r#"'([^']*)'|"([^"]*)"|\(([^()]*)\)=\(([^()]*)\)"#).unwrap();
    let names = lexer::lex(sql, Engine::Postgres).into_iter().filter(|t| matches!(t.kind, lexer::Tok::Word | lexer::Tok::Quoted)).map(|t| t.text(sql).trim_matches(['"', '`', '[', ']']).to_lowercase()).collect::<Vec<_>>();
    rx.replace_all(err, |c: &regex::Captures| {
        if let Some(k) = c.get(3) {
            return format!("({})=(…)", k.as_str());
        }
        let v = c.get(1).or(c.get(2)).map(|m| m.as_str()).unwrap_or("");
        if v.split('.').all(|p| names.contains(&p.to_lowercase())) { c[0].to_string() } else { "'…'".into() }
    })
    .into_owned()
}

fn net(e: reqwest::Error) -> Error {
    let k = if e.is_timeout() { ErrKind::Timeout } else { ErrKind::Network };
    Error::new(k, format!("{} {}", tr("Service d'IA injoignable :", "AI service unreachable:"), e.without_url()))
}

fn client() -> Result<reqwest::Client> {
    init();
    reqwest::Client::builder().timeout(Duration::from_secs(300)).connect_timeout(Duration::from_secs(5)).build().map_err(net)
}

/// Modèles installés sur le service.
pub async fn models(cfg: &Config, key: &str) -> Result<Vec<String>> {
    let base = cfg.url.trim_end_matches('/');
    let c = client()?;
    let (r, list, name) = match cfg.provider {
        Provider::Off => return Ok(vec![]),
        Provider::Ollama => (c.get(format!("{base}/api/tags")), "models", "name"),
        Provider::OpenAi => (c.get(format!("{}/models", openai(base))).bearer_auth(key), "data", "id"),
    };
    let v: serde_json::Value = r.send().await.map_err(net)?.json().await.map_err(net)?;
    Ok(v[list].as_array().into_iter().flatten().filter_map(|m| m[name].as_str().map(String::from)).collect())
}

fn openai(base: &str) -> String {
    if base.ends_with("/v1") { base.into() } else { format!("{base}/v1") }
}

pub async fn ask(cfg: &Config, key: &str, p: &Prompt, cancel: &CancellationToken) -> Result<Answer> {
    let base = cfg.url.trim_end_matches('/');
    let msgs = serde_json::json!([{ "role": "system", "content": p.system }, { "role": "user", "content": p.user }]);
    let c = client()?;
    let r = match cfg.provider {
        Provider::Off => return Err(Error::unsupported(tr("L'assistance par IA est désactivée. Activez-la dans les réglages.", "AI assistance is off. Turn it on in the settings."))),
        Provider::Ollama => c.post(format!("{base}/api/chat")).json(&serde_json::json!({ "model": cfg.model, "messages": msgs, "stream": false, "options": { "temperature": 0.1 } })),
        Provider::OpenAi => c.post(format!("{}/chat/completions", openai(base))).bearer_auth(key).json(&serde_json::json!({ "model": cfg.model, "messages": msgs })),
    };
    let work = async {
        let r = r.send().await.map_err(net)?;
        let st = r.status();
        let v: serde_json::Value = r.json().await.map_err(net)?;
        if !st.is_success() {
            let m = v["error"]["message"].as_str().or(v["error"].as_str()).unwrap_or("").to_string();
            return Err(Error::new(if st.as_u16() == 401 { ErrKind::Auth } else { ErrKind::Other }, format!("{st} {m}")));
        }
        Ok(v["message"]["content"].as_str().or(v["choices"][0]["message"]["content"].as_str()).unwrap_or("").to_string())
    };
    let text = tokio::select! {
        r = work => r?,
        _ = cancel.cancelled() => return Err(Error::cancelled()),
    };
    Ok(answer(p, &text))
}

fn answer(p: &Prompt, text: &str) -> Answer {
    // Certains modèles montrent leur raisonnement avant la réponse.
    let mut t = text.rsplit("</think>").next().unwrap_or(text).trim().to_string();
    for (i, v) in p.masked.iter().enumerate().rev() {
        t = t.replace(&format!("'VALEUR_{}'", i + 1), v).replace(&format!("VALEUR_{}", i + 1), v.trim_matches('\''));
    }
    let sql = regex::Regex::new(r"(?s)```\w*[ \t]*\r?\n(.*?)```").unwrap().captures(&t).map(|c| c[1].trim().to_string());
    Answer { text: t, sql }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::complete::tests::cat;
    #[test]
    fn rien_que_la_structure() {
        let k = cat(Engine::Postgres);
        let p = prompt(&Config::default(), &k, &Task::Fix("SELECT nom FROM clients WHERE ville = 'Secret' AND id = 12345 -- note".into(), "duplicate key (email)=(a@b.fr) for \"clients\" near 'Dupont'".into()));
        let all = format!("{}{}", p.system, p.user);
        for s in ["Secret", "12345", "a@b.fr", "Dupont", "note"] {
            assert!(!all.contains(s), "{s} : {all}");
        }
        assert!(all.contains("clients") && all.contains("VALEUR_1"));
        let a = answer(&p, "<think>x</think>Voici :\n```sql\nSELECT nom FROM clients WHERE ville = 'VALEUR_1' AND id > 'VALEUR_2'\n```\nfin");
        assert_eq!(a.sql.unwrap(), "SELECT nom FROM clients WHERE ville = 'Secret' AND id > 12345");
        assert_eq!(Config::default().provider, Provider::Off);
        assert!(Config::default().local());
    }
}
