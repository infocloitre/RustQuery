//! Projet : dossier de fichiers texte, à suivre dans Git, sans aucun mot de passe.

use crate::store::{SavedQuery, Snippet, Store};
use crate::*;
use std::path::Path;

fn safe(s: &str) -> String {
    let n: String = s.chars().map(|c| if c.is_alphanumeric() || matches!(c, '-' | '_' | ' ' | '.') { c } else { '_' }).collect();
    let n = n.trim().trim_matches('.').to_string();
    if n.is_empty() { "sans-nom".into() } else { n }
}

/// N'écrit que si le contenu change : Git ne voit que les vraies modifications.
fn put(p: &Path, s: &str) -> Result<()> {
    if std::fs::read_to_string(p).ok().as_deref() != Some(s) {
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d)?;
        }
        std::fs::write(p, s)?;
    }
    Ok(())
}

/// Écrit connexions, requêtes, extraits et modèles dans le dossier.
pub fn save(st: &Store, dir: &Path) -> Result<usize> {
    let mut conns = st.connections()?;
    conns.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
    put(&dir.join("connexions.json"), &(config::export_connections(&conns)? + "\n"))?;
    let mut n = conns.len();
    let mut kept = vec![];
    for q in st.queries(None)? {
        let c = conns.iter().find(|c| c.id == q.conn_id);
        let ext = if c.is_some_and(|c| c.engine == Engine::Mongo) { "js" } else { "sql" };
        let mark = if ext == "js" { "//" } else { "--" };
        let mut p = dir.join("requetes").join(safe(&c.map_or("general".into(), |c| c.label()))).join(format!("{}.{ext}", safe(&q.name)));
        if kept.contains(&p) {
            p = p.with_file_name(format!("{}-{}.{ext}", safe(&q.name), &q.id[..q.id.len().min(8)]));
        }
        put(&p, &format!("{mark} rustquery id={} connexion={} base={} schema={}\n{}\n", q.id, q.conn_id, q.db, q.schema, q.sql.trim_end()))?;
        kept.push(p);
        n += 1;
    }
    prune(&dir.join("requetes"), &kept);
    let sn = st.snippets(None)?;
    put(&dir.join("extraits.json"), &(serde_json::to_string_pretty(&sn)? + "\n"))?;
    let mut kept = vec![];
    for m in st.models()? {
        let p = dir.join("modeles").join(format!("{}.json", safe(&m.name)));
        put(&p, &(serde_json::to_string_pretty(&m)? + "\n"))?;
        kept.push(p);
        n += 1;
    }
    prune(&dir.join("modeles"), &kept);
    Ok(n + sn.len())
}

/// Retire les fichiers que RustQuery avait écrits et dont l'objet n'existe plus.
fn prune(dir: &Path, kept: &[std::path::PathBuf]) {
    for f in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = f.path();
        if p.is_dir() {
            prune(&p, kept);
        } else if !kept.contains(&p) && std::fs::read_to_string(&p).is_ok_and(|s| header(&s).is_some() || (p.extension().is_some_and(|e| e == "json") && serde_json::from_str::<model::Model>(&s).is_ok())) {
            let _ = std::fs::remove_file(&p);
        }
    }
}

fn header(s: &str) -> Option<(SavedQuery, usize)> {
    let l = s.lines().next()?;
    let r = l.trim_start_matches(['-', '/', ' ']).strip_prefix("rustquery ")?;
    let field = |k: &str, next: &str| -> String {
        let Some(i) = r.find(&format!("{k}=")) else { return String::new() };
        let v = &r[i + k.len() + 1..];
        (if next.is_empty() { v } else { v.split(&format!(" {next}=")).next().unwrap_or(v) }).to_string()
    };
    Some((SavedQuery { id: field("id", "connexion"), conn_id: field("connexion", "base"), db: field("base", "schema"), schema: field("schema", ""), ..Default::default() }, l.len()))
}

/// Relit le dossier : ajoute et met à jour, sans rien supprimer de l'application.
pub fn load(st: &Store, dir: &Path) -> Result<usize> {
    let mut n = 0;
    if let Ok(t) = std::fs::read_to_string(dir.join("connexions.json")) {
        // Contrairement à l'import, les identifiants sont gardés : les requêtes y font référence.
        config::import_connections(&t)?;
        for c in serde_json::from_str::<config::ExportFile>(&t)?.connections {
            st.save_connection(&c)?;
            n += 1;
        }
    }
    fn walk(d: &Path, f: &mut dyn FnMut(&Path)) {
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            if e.path().is_dir() { walk(&e.path(), f) } else { f(&e.path()) }
        }
    }
    let conns = st.connections()?;
    let mut err = Ok(());
    walk(&dir.join("requetes"), &mut |p| {
        let Ok(s) = std::fs::read_to_string(p) else { return };
        let (mut q, skip) = header(&s).unwrap_or_default();
        if q.id.is_empty() {
            // Fichier ajouté à la main : rattaché à la connexion du dossier.
            q.id = uuid::Uuid::new_v4().to_string();
            let folder = p.parent().and_then(|d| d.file_name()).map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
            q.conn_id = conns.iter().find(|c| safe(&c.label()) == folder).map(|c| c.id.clone()).unwrap_or_default();
        }
        q.name = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        q.sql = s[skip..].trim().to_string();
        match st.save_query(&q) {
            Ok(()) => n += 1,
            Err(e) => err = Err(e),
        }
    });
    err?;
    if let Ok(t) = std::fs::read_to_string(dir.join("extraits.json")) {
        for s in serde_json::from_str::<Vec<Snippet>>(&t)? {
            st.save_snippet(&s)?;
            n += 1;
        }
    }
    let mut err = Ok(());
    walk(&dir.join("modeles"), &mut |p| {
        if let Some(m) = std::fs::read_to_string(p).ok().and_then(|s| serde_json::from_str::<model::Model>(&s).ok()) {
            match st.save_model(&m) {
                Ok(()) => n += 1,
                Err(e) => err = Err(e),
            }
        }
    });
    err?;
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn aller_retour() {
        let d = tempfile::tempdir().unwrap();
        let a = Store::open(&d.path().join("a.db")).unwrap();
        let c = Connection { name: "Prod / été".into(), ..Connection::new(Engine::Postgres) };
        a.save_connection(&c).unwrap();
        a.save_query(&SavedQuery { id: "q1".into(), conn_id: c.id.clone(), db: "ventes 2".into(), schema: "public".into(), name: "Top: clients".into(), sql: "SELECT 1;".into() }).unwrap();
        a.save_model(&model::Model { name: "m".into(), ..Default::default() }).unwrap();
        let p = d.path().join("projet");
        save(&a, &p).unwrap();
        std::fs::write(p.join("requetes/Prod _ été/ajout.sql"), "SELECT 2;").unwrap();
        let b = Store::open(&d.path().join("b.db")).unwrap();
        load(&b, &p).unwrap();
        let q = b.queries(None).unwrap();
        assert_eq!(q.len(), 2);
        assert!(q.iter().any(|q| q.id == "q1" && q.db == "ventes 2" && q.sql == "SELECT 1;"));
        assert!(q.iter().all(|q| q.conn_id == c.id));
        assert_eq!(b.models().unwrap().len(), 1);
        // Supprimée de l'application : son fichier part, le fichier manuel reste.
        a.delete_query("q1").unwrap();
        save(&a, &p).unwrap();
        assert!(!p.join("requetes/Prod _ été/Top_ clients.sql").exists() && p.join("requetes/Prod _ été/ajout.sql").exists());
    }
}
