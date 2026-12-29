//! Dictionnaire de données en HTML ou PDF (STR-07).

use crate::*;
use std::path::Path;

pub fn html(title: &str, engine: Engine, snap: &sync::Snapshot) -> String {
    let e = |s: &str| quick_xml::escape::escape(s).into_owned();
    let mut s = format!(
        "<!doctype html><html lang=\"{}\"><head><meta charset=\"utf-8\"><title>{t}</title><style>body{{font:14px/1.5 'Segoe UI',system-ui,sans-serif;margin:32px auto;max-width:1100px;padding:0 24px;color:#0f172a}}h1{{font-size:26px}}h2{{font-size:19px;margin-top:40px;border-bottom:2px solid #1e3a5f;padding-bottom:4px}}table{{border-collapse:collapse;width:100%;margin:12px 0}}th,td{{text-align:left;padding:5px 10px;border-bottom:1px solid #e2e8f0;vertical-align:top}}th{{background:#f1f5f9}}code{{font-family:Consolas,monospace;font-size:13px}}nav a{{display:inline-block;margin:0 14px 4px 0}}.k{{color:#b45309;font-weight:600}}@media print{{h2{{break-after:avoid}}tr{{break-inside:avoid}}}}</style></head><body><h1>{t}</h1><p>{} · {} {} · {}</p><nav>",
        if english() { "en" } else { "fr" },
        engine.label(),
        snap.tables.len(),
        tr("tables", "tables"),
        store::now(),
        t = e(title)
    );
    for t in &snap.tables {
        s += &format!("<a href=\"#{0}\">{0}</a>", e(&t.name));
    }
    s += "</nav>";
    for t in &snap.tables {
        s += &format!("<h2 id=\"{0}\">{0}</h2>", e(&t.name));
        if !t.comment.is_empty() {
            s += &format!("<p>{}</p>", e(&t.comment));
        }
        s += &format!("<table><tr><th></th><th>{}</th><th>{}</th><th>{}</th><th>{}</th><th>{}</th></tr>", tr("Colonne", "Column"), "Type", tr("Obligatoire", "Required"), tr("Défaut", "Default"), tr("Description", "Description"));
        for c in &t.columns {
            s += &format!("<tr><td class=\"k\">{}</td><td><code>{}</code></td><td><code>{}</code></td><td>{}</td><td><code>{}</code></td><td>{}</td></tr>", mark(t, c), e(&c.name), e(&c.type_name), if c.nullable { "" } else { "✓" }, e(c.default.as_deref().or(c.generated.as_deref()).unwrap_or("")), e(&c.comment));
        }
        s += "</table>";
        let mut li: Vec<String> = t.foreign_keys.iter().map(|f| format!("{} → <a href=\"#{1}\">{1}</a> ({2})", e(&f.columns.join(", ")), e(&f.ref_table), e(&f.ref_columns.join(", ")))).collect();
        li.extend(t.indexes.iter().map(|i| format!("{} <code>{}</code> ({})", if i.unique { tr("Index unique", "Unique index") } else { "Index" }, e(&i.name), e(&i.columns.join(", ")))));
        li.extend(t.checks.iter().map(|c| format!("{} <code>{}</code>", tr("Contrainte", "Constraint"), e(&c.expr))));
        li.extend(t.triggers.iter().map(|c| format!("{} <code>{}</code>", tr("Déclencheur", "Trigger"), e(&c.name))));
        if !li.is_empty() {
            s += &format!("<ul>{}</ul>", li.iter().map(|l| format!("<li>{l}</li>")).collect::<String>());
        }
    }
    for (o, src) in &snap.code {
        s += &format!("<h2>{} · {}</h2><pre><code>{}</code></pre>", o.kind.plural(), e(&o.name), e(src));
    }
    s + "</body></html>"
}

fn mark(t: &TableDef, c: &ColumnDef) -> &'static str {
    if t.primary_key.contains(&c.name) { "PK" } else if t.foreign_keys.iter().any(|f| f.columns.contains(&c.name)) { "FK" } else { "" }
}

/// Pages A4 (794 × 1123 points d'écran), dessinées en SVG.
fn pages(title: &str, engine: Engine, snap: &sync::Snapshot) -> Vec<String> {
    const W: f32 = 794.0;
    const H: f32 = 1123.0;
    let e = |s: &str| quick_xml::escape::escape(s).into_owned();
    let cut = |s: &str, n: usize| if s.chars().count() > n { format!("{}…", s.chars().take(n - 1).collect::<String>()) } else { s.to_string() };
    let mut out: Vec<String> = vec![];
    let mut cur = String::new();
    let mut y = 60.0;
    let text = |x: f32, y: f32, s: &str, style: &str| format!("<text x=\"{x}\" y=\"{y}\" {style}>{}</text>", e(s));
    let mut room = |cur: &mut String, y: &mut f32, need: f32| {
        if *y + need > H - 60.0 {
            out.push(std::mem::take(cur));
            *y = 60.0;
        }
    };
    cur += &text(48.0, y, &cut(title, 60), "font-size=\"22\" font-weight=\"bold\"");
    cur += &text(48.0, y + 22.0, &format!("{} · {} tables · {}", engine.label(), snap.tables.len(), store::now()), "font-size=\"11\" fill=\"#64748b\"");
    y += 60.0;
    let cols = [48.0, 74.0, 240.0, 390.0, 430.0, 560.0];
    for t in &snap.tables {
        room(&mut cur, &mut y, 90.0);
        cur += &text(48.0, y, &cut(&t.name, 70), "font-size=\"15\" font-weight=\"bold\" fill=\"#1e3a5f\"");
        y += 8.0;
        if !t.comment.is_empty() {
            y += 12.0;
            cur += &text(48.0, y, &cut(&t.comment, 120), "font-size=\"10\" fill=\"#334155\"");
            y += 6.0;
        }
        cur += &format!("<rect x=\"48\" y=\"{y}\" width=\"{}\" height=\"18\" fill=\"#f1f5f9\"/>", W - 96.0);
        for (x, h) in cols.iter().zip(["", tr("Colonne", "Column"), "Type", tr("Obl.", "Req."), tr("Défaut", "Default"), "Description"]) {
            cur += &text(*x + 4.0, y + 13.0, h, "font-size=\"10\" font-weight=\"bold\"");
        }
        y += 18.0;
        for c in &t.columns {
            room(&mut cur, &mut y, 18.0);
            let d = c.default.as_deref().or(c.generated.as_deref()).unwrap_or("");
            for (x, (v, n)) in cols.iter().zip([(mark(t, c), 4), (c.name.as_str(), 27), (c.type_name.as_str(), 25), (if c.nullable { "" } else { "✓" }, 2), (d, 21), (c.comment.as_str(), 32)]) {
                cur += &text(*x + 4.0, y + 12.0, &cut(v, n), "font-size=\"10\"");
            }
            y += 17.0;
            cur += &format!("<path d=\"M48 {y} H{}\" stroke=\"#e2e8f0\" stroke-width=\"0.6\"/>", W - 48.0);
        }
        let mut notes: Vec<String> = t.foreign_keys.iter().map(|f| format!("{} → {} ({})", f.columns.join(", "), f.ref_table, f.ref_columns.join(", "))).collect();
        notes.extend(t.indexes.iter().map(|i| format!("{} {} ({})", if i.unique { tr("Index unique", "Unique index") } else { "Index" }, i.name, i.columns.join(", "))));
        for n in notes {
            room(&mut cur, &mut y, 14.0);
            y += 13.0;
            cur += &text(56.0, y, &format!("• {}", cut(&n, 118)), "font-size=\"9.5\" fill=\"#475569\"");
        }
        y += 34.0;
    }
    out.push(cur);
    let n = out.len();
    out.iter()
        .enumerate()
        .map(|(i, b)| format!("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{W}\" height=\"{H}\" viewBox=\"0 0 {W} {H}\" font-family=\"Segoe UI, Inter, DejaVu Sans, sans-serif\"><rect width=\"{W}\" height=\"{H}\" fill=\"#fff\"/>{b}<text x=\"{}\" y=\"{}\" font-size=\"9\" fill=\"#64748b\" text-anchor=\"end\">{} / {n}</text></svg>", W - 48.0, H - 30.0, i + 1))
        .collect()
}

pub fn save(path: &Path, title: &str, engine: Engine, snap: &sync::Snapshot) -> Result<()> {
    let pdf = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
    let data = if pdf { model::pdf(&pages(title, engine, snap))? } else { html(title, engine, snap).into_bytes() };
    Ok(std::fs::write(path, data)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn html_et_pdf() {
        let t = |i: usize| TableDef { name: format!("table_{i}"), columns: (0..12).map(|k| ColumnDef { name: format!("c{k}"), type_name: "text".into(), comment: "<é>".into(), ..Default::default() }).collect(), ..Default::default() };
        let s = sync::Snapshot { tables: (0..20).map(t).collect(), ..Default::default() };
        assert!(html("Base & cie", Engine::Postgres, &s).contains("&lt;é&gt;"));
        assert!(pages("x", Engine::Postgres, &s).len() > 3);
        let d = tempfile::tempdir().unwrap();
        save(&d.path().join("a.pdf"), "x", Engine::Postgres, &s).unwrap();
        assert!(std::fs::read(d.path().join("a.pdf")).unwrap().starts_with(b"%PDF"));
    }
}
