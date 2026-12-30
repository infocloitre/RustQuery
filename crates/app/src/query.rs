//! Onglet de requête : éditeur, exécution, résultats, messages, plan (REQ-01 à REQ-13).

use crate::cmd::Cmd;
use crate::docs::{Docs, How};
use crate::grid::{Grid, GridEvent};
use crate::prelude::*;
use crate::workspace::open_page;
use gpui::HighlightStyle;
use gpui_component::input::{CompletionProvider, DefinitionProvider, HoverProvider, Rope, RopeExt as _};
use rustquery_core::complete::{self, Catalog, SugKind};
use rustquery_core::config::Env;
use rustquery_core::lexer::{self, Tok};
use rustquery_core::plan::Plan;
use rustquery_core::session::{statements, ExecState, Execution, Runner, Statement};
use rustquery_core::store::{HistoryItem, SavedQuery, Snippet};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::Ordering;

/// Catalogue partagé entre l'éditeur et ses aides.
#[derive(Default)]
pub struct Aid {
    pub cat: Option<Arc<Catalog>>,
    pub snippets: Arc<Vec<Snippet>>,
    /// Numéro du dernier chargement demandé : un plus ancien n'écrase pas un plus récent.
    load: usize,
}
type SharedAid = Rc<RefCell<Aid>>;

struct Helper(SharedAid, String, Engine);

impl CompletionProvider for Helper {
    fn completions(&self, text: &Rope, offset: usize, _: lsp_types::CompletionContext, _: &mut Window, cx: &mut App) -> Task<anyhow::Result<lsp_types::CompletionResponse>> {
        let a = self.0.borrow();
        // Sans connexion, les fonctions et les mots-clés du moteur restent proposés.
        let cat = a.cat.clone().unwrap_or_else(|| Arc::new(Catalog::empty(self.2)));
        let sn = a.snippets.clone();
        let text = text.clone();
        cx.background_spawn(async move {
            let src = text.to_string();
            let v = complete::complete(&cat, &src, offset, &sn);
            let items = v
                .into_iter()
                .enumerate()
                .map(|(i, s)| {
                    use lsp_types::CompletionItemKind as K;
                    let snippet = s.kind == SugKind::Snippet;
                    lsp_types::CompletionItem {
                        label: s.label.clone(),
                        kind: Some(match s.kind {
                            SugKind::Keyword | SugKind::Operator => K::KEYWORD,
                            SugKind::Schema => K::MODULE,
                            SugKind::Table | SugKind::View => K::CLASS,
                            SugKind::Column => K::FIELD,
                            SugKind::Function => K::FUNCTION,
                            SugKind::Alias => K::VARIABLE,
                            SugKind::Join => K::REFERENCE,
                            SugKind::Snippet => K::SNIPPET,
                        }),
                        detail: Some(if s.detail.is_empty() { s.kind.label().into() } else { s.detail }),
                        sort_text: Some(format!("{i:05}")),
                        filter_text: Some(src.get(s.range.clone()).unwrap_or("").to_string()),
                        insert_text_format: snippet.then_some(lsp_types::InsertTextFormat::SNIPPET),
                        text_edit: Some(lsp_types::CompletionTextEdit::Edit(lsp_types::TextEdit { range: lsp_types::Range { start: text.offset_to_position(s.range.start), end: text.offset_to_position(s.range.end) }, new_text: s.insert })),
                        ..Default::default()
                    }
                })
                .collect();
            Ok(lsp_types::CompletionResponse::Array(items))
        })
    }
    fn is_completion_trigger(&self, _: usize, s: &str, _: &mut App) -> bool {
        s.chars().count() == 1 && s.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | '$'))
            // Après une virgule, une espace ou un signe égal, la suite probable aide aussi.
            || matches!(s, " " | "=")
    }
}

impl HoverProvider for Helper {
    fn hover(&self, text: &Rope, offset: usize, _: &mut Window, cx: &mut App) -> Task<anyhow::Result<Option<lsp_types::Hover>>> {
        let Some(cat) = self.0.borrow().cat.clone() else { return Task::ready(Ok(None)) };
        let text = text.clone();
        cx.background_spawn(async move {
            Ok(complete::hover(&cat, &text.to_string(), offset).map(|h| lsp_types::Hover {
                contents: lsp_types::HoverContents::Markup(lsp_types::MarkupContent { kind: lsp_types::MarkupKind::Markdown, value: h.text }),
                range: Some(lsp_types::Range { start: text.offset_to_position(h.range.start), end: text.offset_to_position(h.range.end) }),
            }))
        })
    }
}

impl DefinitionProvider for Helper {
    fn definitions(&self, text: &Rope, offset: usize, _: &mut Window, _: &mut App) -> Task<anyhow::Result<Vec<lsp_types::LocationLink>>> {
        let Some(cat) = self.0.borrow().cat.clone() else { return Task::ready(Ok(vec![])) };
        let Some((h, t)) = complete::hover(&cat, &text.to_string(), offset).and_then(|h| h.target.clone().map(|t| (h, t))) else { return Task::ready(Ok(vec![])) };
        // L'adresse porte l'objet à ouvrir ; elle est lue par `show_document`.
        // Une autre base MySQL tient lieu de schéma dans le catalogue.
        let (mut t, mut db) = (t, cat.db.clone());
        if cat.engine == Engine::MySql && !t.schema.is_empty() {
            db = std::mem::take(&mut t.schema);
        }
        let json = serde_json::to_vec(&(&self.1, &db, &t)).unwrap_or_default();
        let hex: String = json.iter().map(|b| format!("{b:02x}")).collect();
        let Ok(uri) = format!("rustquery://object/{hex}").parse() else { return Task::ready(Ok(vec![])) };
        let r = lsp_types::Range { start: text.offset_to_position(h.range.start), end: text.offset_to_position(h.range.end) };
        Task::ready(Ok(vec![lsp_types::LocationLink { origin_selection_range: Some(r), target_uri: uri, target_range: Default::default(), target_selection_range: Default::default() }]))
    }
}

fn show_document(p: &lsp_types::ShowDocumentParams, window: &mut Window, cx: &mut App) -> bool {
    let u = p.uri.to_string();
    let Some(h) = u.strip_prefix("rustquery://object/") else { return false };
    let b: Vec<u8> = (0..h.len() / 2).filter_map(|i| u8::from_str_radix(&h[i * 2..i * 2 + 2], 16).ok()).collect();
    if let Ok((c, d, o)) = serde_json::from_slice::<(String, String, DbObject)>(&b) {
        window.defer(cx, move |w, cx| crate::tools::open_definition(&c, &d, &o, w, cx));
    }
    true
}

/// Couleurs du code, par nature de mot.
fn colors(cx: &App) -> [Hsla; 5] {
    let c = |l: u32, d: u32| -> Hsla { gpui::rgb(if cx.theme().is_dark() { d } else { l }).into() };
    [c(0x1d4ed8, 0x7db2ff), c(0x15803d, 0x8fd694), c(0xb45309, 0xf0b36a), c(0x6b7280, 0x8b93a1), c(0x9333ea, 0xd0a6ff)]
}

fn highlight(src: &str, e: Engine) -> Vec<(std::ops::Range<usize>, usize)> {
    let toks = lexer::lex(src, e);
    let mut out = vec![];
    for (i, t) in toks.iter().enumerate() {
        let k = match t.kind {
            Tok::Word => {
                let w = t.text(src);
                let call = toks.get(i + 1).is_some_and(|n| n.text(src) == "(");
                if e.keywords().iter().any(|k| k.eq_ignore_ascii_case(w)) {
                    0
                } else if call || (e == Engine::Mongo && w.starts_with('$')) {
                    4
                } else {
                    continue;
                }
            }
            Tok::Str => 1,
            Tok::Num => 2,
            Tok::Param => 2,
            Tok::Comment => 3,
            _ => continue,
        };
        out.push((t.start..t.end, k));
    }
    out
}

/// Éditeur de code avec couleurs, complétion, erreurs et définitions ; partagé avec d'autres écrans.
pub struct Code {
    pub editor: Entity<EditorState>,
    pub engine: Engine,
    pub aid: SharedAid,
    deco: gpui_component::input::TextDecorationCollection,
    work: Task<()>,
    check: bool,
    /// Texte montré, jamais modifié : aperçus et définitions.
    readonly: bool,
    dark: bool,
    _subs: Vec<Subscription>,
}
pub enum CodeEvent {
    Change,
}
impl EventEmitter<CodeEvent> for Code {}

impl Code {
    pub fn new(engine: Engine, conn: &str, src: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let aid: SharedAid = Default::default();
        aid.borrow_mut().snippets = Arc::new(core(cx).store.snippets(Some(engine)).unwrap_or_default());
        let mut deco = None;
        let editor = cx.new(|cx| {
            let mut e = EditorState::new(window, cx).line_number(true).folding(true).soft_wrap(false).default_value(Str::from(src.to_string()));
            let h = Rc::new(Helper(aid.clone(), conn.to_string(), engine));
            let l = e.lsp_mut();
            l.completion_provider = Some(h.clone());
            l.hover_provider = Some(h.clone());
            l.definition_provider = Some(h);
            l.show_document = Some(Rc::new(show_document));
            l.completion_menu.max_width = px(560.);
            // « no » se trouve aussi au milieu de « num_nonnulls » : c'est là qu'il est coloré.
            l.set_completion_highlighter(Rc::new(|q, i| gpui_component::input::highlight_contains(i.filter_text.as_deref().unwrap_or(q).trim_start_matches(['"', '`', '[']), i)));
            deco = Some(e.create_decorations_collection(vec![], cx));
            e
        });
        let _subs = vec![cx.subscribe_in(&editor, window, |t: &mut Self, _, e: &InputEvent, window, cx| {
            if matches!(e, InputEvent::Change) {
                t.paint(window, cx);
                cx.emit(CodeEvent::Change);
            }
        })];
        let mut t = Code { editor, engine, aid, deco: deco.unwrap(), work: Task::ready(()), check: true, readonly: false, dark: cx.theme().is_dark(), _subs };
        t.paint(window, cx);
        t
    }
    pub fn text(&self, cx: &App) -> String {
        self.editor.read(cx).value().to_string()
    }
    pub fn set_text(&mut self, s: &str, window: &mut Window, cx: &mut Context<Self>) {
        let s = s.to_string();
        self.editor.update(cx, |e, cx| e.replace_all(s, window, cx));
    }
    pub fn insert(&mut self, s: &str, window: &mut Window, cx: &mut Context<Self>) {
        let s = s.to_string();
        self.editor.update(cx, |e, cx| {
            e.replace(s, window, cx);
            e.focus(window, cx);
        });
    }
    /// Colore et vérifie. Un petit texte est coloré tout de suite, un grand en tâche de fond.
    fn paint(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let e = self.engine;
        let rope = self.editor.read(cx).text().clone();
        let small = rope.len() < 40_000;
        if small {
            let v = highlight(&rope.to_string(), e);
            self.put(v, cx);
        }
        let cat = self.aid.borrow().cat.clone().filter(|_| self.check);
        self.work = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(if small { 350 } else { 150 })).await;
            let r = rope.clone();
            let (v, d) = cx
                .background_spawn(async move {
                    let src = r.to_string();
                    let v = if small { None } else { Some(highlight(&src, e)) };
                    (v, cat.filter(|_| src.len() < 400_000).map(|c| complete::diagnose(&c, &src)).unwrap_or_default())
                })
                .await;
            let _ = this.update(cx, |t, cx| {
                if let Some(v) = v {
                    t.put(v, cx);
                }
                t.diagnose(d.into_iter().map(|d| (d.range, d.message, d.error)).collect(), cx);
            });
        });
    }
    fn put(&mut self, v: Vec<(std::ops::Range<usize>, usize)>, cx: &mut Context<Self>) {
        let c = colors(cx);
        let v = v.into_iter().map(|(r, k)| gpui_component::input::TextDecoration::new(r, HighlightStyle { color: Some(c[k]), ..Default::default() })).collect();
        self.deco.set(v, cx);
    }
    pub fn diagnose(&mut self, v: Vec<(std::ops::Range<usize>, String, bool)>, cx: &mut Context<Self>) {
        use gpui_component::highlighter::{Diagnostic, DiagnosticSeverity as S};
        self.editor.update(cx, |e, cx| {
            let t = e.text().clone();
            if let Some(d) = e.diagnostics_mut() {
                d.reset(&t);
                for (r, m, err) in v {
                    let r = t.offset_to_position(r.start.min(t.len()))..t.offset_to_position(r.end.min(t.len()));
                    d.push(Diagnostic::new(r, m).with_severity(if err { S::Error } else { S::Warning }));
                }
            }
            cx.notify();
        });
    }
    /// Charge le catalogue qui sert à la complétion.
    pub fn catalog(&mut self, s: &Arc<Session>, db: &str, schema: &str, window: &mut Window, cx: &mut Context<Self>) {
        let (s, db, schema) = (s.clone(), db.to_string(), schema.to_string());
        let n = {
            let mut a = self.aid.borrow_mut();
            a.load += 1;
            a.load
        };
        let s2 = s.clone();
        bg(window, cx, async move { Catalog::load(&s, &db, &schema).await }, move |t: &mut Self, r, window, cx| {
            if t.aid.borrow().load != n {
                return;
            }
            match r {
                Ok(c) => {
                    let c = Arc::new(c);
                    t.set_catalog(c.clone(), window, cx);
                    // Le schéma de l'onglet d'abord, le reste de la base ensuite.
                    bg(window, cx, async move { Ok(c.load_rest(&s2).await) }, move |t: &mut Self, r: Result<Catalog>, window, cx| {
                        let last = t.aid.borrow().load == n;
                        if let (Ok(c), true) = (r, last) {
                            t.set_catalog(Arc::new(c), window, cx);
                        }
                    });
                }
                Err(e) => warn(format!("{} {}", tr("Complétion sans les tables :", "Completion without tables:"), e.message), window, cx),
            }
        });
    }
    fn set_catalog(&mut self, c: Arc<Catalog>, window: &mut Window, cx: &mut Context<Self>) {
        self.aid.borrow_mut().cat = Some(c);
        self.paint(window, cx);
    }
}

impl Code {
    pub fn locked(mut self) -> Self {
        self.readonly = true;
        self
    }
}

impl Render for Code {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.dark != cx.theme().is_dark() {
            self.dark = cx.theme().is_dark();
            self.paint(window, cx);
        }
        div().size_full().font_family(cx.theme().mono_font_family.clone()).text_size(px(core(cx).set.editor_size)).child(Editor::new(&self.editor).readonly(self.readonly).h_full().bordered(false))
    }
}

// ------------------------------------------------ onglet

#[derive(Clone, Copy, PartialEq)]
enum Pane {
    Result(usize),
    Messages,
    Plan,
}

struct Shown {
    label: Str,
    grid: Entity<Grid>,
    docs: Option<Entity<Docs>>,
    pinned: bool,
    /// Vue documents déjà chargée avec le résultat complet.
    loaded: bool,
}

pub struct QueryPage {
    pub conn: String,
    pub db: String,
    pub schema: String,
    name: String,
    saved: Option<SavedQuery>,
    /// Texte enregistré, pour le point « non enregistré ».
    clean: String,
    pub code: Entity<Code>,
    runner: Option<Arc<Runner>>,
    manual: bool,
    pub exec: Option<Arc<Execution>>,
    state: ExecState,
    shown: Vec<Shown>,
    pane: Pane,
    plan: Option<Arc<Plan>>,
    planning: Option<CancellationToken>,
    pub params: HashMap<String, Option<String>>,
    compared: Option<Str>,
    /// Le catalogue de la complétion a été demandé ; une ouverture de connexion a été tentée.
    linked: bool,
    tried: bool,
    _subs: Vec<Subscription>,
}

/// Ouvre un nouvel onglet de requête.
pub fn open(conn: &str, db: &str, schema: &str, sql: &str, run: bool, window: &mut Window, cx: &mut App) -> Option<Entity<QueryPage>> {
    let c = core(cx).conn(conn)?.clone();
    let p = cx.new(|cx| QueryPage::new(&c, db, schema, sql, window, cx));
    open_page(p.clone(), window, cx);
    if run {
        let p = p.clone();
        window.defer(cx, move |w, cx| p.update(cx, |p, cx| p.run(true, w, cx)));
    } else {
        p.update(cx, |p, cx| p.link(true, window, cx));
    }
    Some(p)
}

pub fn open_saved(q: SavedQuery, window: &mut Window, cx: &mut App) {
    let Some(c) = core(cx).conn(&q.conn_id).cloned() else { return };
    let p = cx.new(|cx| {
        let mut p = QueryPage::new(&c, &q.db, &q.schema, &q.sql, window, cx);
        p.name = q.name.clone();
        p.clean = q.sql.clone();
        p.saved = Some(q);
        p
    });
    open_page(p, window, cx);
}

/// Prévient les écrans que les données locales ont changé.
pub fn touch(cx: &mut App) {
    cx.update_global::<Core, _>(|c, _| c.reload());
}

impl QueryPage {
    pub fn new(c: &Connection, db: &str, schema: &str, sql: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let code = cx.new(|cx| Code::new(c.engine, &c.id, sql, window, cx));
        let _subs = vec![cx.subscribe_in(&code, window, |t: &mut Self, _, _: &CodeEvent, window, cx| {
            t.link(false, window, cx);
            cx.notify();
        })];
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
        let mut p = QueryPage {
            conn: c.id.clone(),
            db: db.into(),
            schema: schema.into(),
            name: format!("{} {}", tr("Requête", "Query"), N.fetch_add(1, Ordering::Relaxed)),
            saved: None,
            clean: String::new(),
            code,
            runner: None,
            manual: false,
            exec: None,
            state: ExecState::default(),
            shown: vec![],
            pane: Pane::Result(0),
            plan: None,
            planning: None,
            params: HashMap::new(),
            compared: None,
            linked: false,
            tried: false,
            _subs,
        };
        if p.schema.is_empty() && !p.db.is_empty() {
            p.schema = c.engine.default_schema().into();
        }
        // Onglet rouvert sans connexion : le catalogue attendra la première frappe.
        if let Some(s) = core(cx).sessions.get(&c.id).cloned() {
            p.attach(&s, window, cx);
        }
        p
    }

    pub fn restore(s: &Saved, window: &mut Window, cx: &mut Context<Self>) -> Option<Self> {
        let c = core(cx).conn(&s.conn)?.clone();
        let mut p = Self::new(&c, &s.db, &s.schema, &s.text, window, cx);
        p.name = s.name.clone();
        p.clean = s.json["clean"].as_str().unwrap_or("").into();
        p.saved = s.json["saved"].as_str().and_then(|id| core(cx).store.queries(None).ok()?.into_iter().find(|q| q.id == id));
        Some(p)
    }

    /// Donne un nom à un onglet ouvert par programme, sans le marquer modifié.
    pub fn named(&mut self, name: &str, clean: &str) {
        self.name = name.into();
        self.clean = clean.into();
    }

    pub fn engine(&self, cx: &App) -> Engine {
        core(cx).conn(&self.conn).map(|c| c.engine).unwrap_or_default()
    }

    /// Obtient le catalogue de la complétion, en ouvrant la connexion au besoin.
    /// `ask` : l'utilisateur vient d'ouvrir l'onglet, un mot de passe peut lui être demandé ;
    /// pendant la frappe, une connexion impossible reste silencieuse.
    fn link(&mut self, ask: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.linked {
            return;
        }
        let id = self.conn.clone();
        if let Some(s) = core(cx).sessions.get(&id).cloned() {
            return self.attach(&s, window, cx);
        }
        // Un seul essai ; ensuite, une session ouverte ailleurs suffira.
        if std::mem::replace(&mut self.tried, true) {
            return;
        }
        if ask {
            let this = cx.entity().downgrade();
            return window.defer(cx, move |window, cx| with_session(&id, window, cx, move |s, window, cx| drop(this.update(cx, |t, cx| t.attach(&s, window, cx)))));
        }
        crate::state::try_session(&id, window, cx, |t: &mut Self, s, window, cx| t.attach(&s, window, cx));
    }

    fn attach(&mut self, s: &Arc<Session>, window: &mut Window, cx: &mut Context<Self>) {
        self.linked = true;
        if self.db.is_empty() {
            self.db = s.default_db();
        }
        if self.schema.is_empty() {
            self.schema = s.engine().default_schema().into();
        }
        let (db, sc) = (self.db.clone(), self.schema.clone());
        self.code.update(cx, |c, cx| c.catalog(s, &db, &sc, window, cx));
        // Les listes de bases et de schémas alimentent le fil d'Ariane.
        let (s, db) = (s.clone(), self.db.clone());
        bg(window, cx, async move { drop((s.databases().await, s.schemas(&db).await)) }, |_: &mut Self, _, _, _| {});
    }

    fn move_to(&mut self, db: String, schema: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.runner.as_ref().is_some_and(|r| r.pending()) {
            return warn(tr("Validez ou annulez d'abord la transaction ouverte", "Commit or roll back the open transaction first"), window, cx);
        }
        self.db = db;
        self.schema = schema;
        self.runner = None;
        if let Some(s) = core(cx).sessions.get(&self.conn).cloned() {
            self.attach(&s, window, cx);
        }
        cx.notify();
    }

    /// Dernière grille de résultat.
    pub fn grid(&self) -> Option<&Entity<Grid>> {
        self.shown.last().map(|s| &s.grid)
    }

    fn running(&self) -> bool {
        self.exec.is_some() || self.planning.is_some()
    }

    /// Instructions à lancer : la sélection, l'instruction sous le curseur, ou tout.
    fn chosen(&self, all: bool, cx: &App) -> Vec<Statement> {
        let c = self.code.read(cx);
        let e = c.editor.read(cx);
        let src = e.value().to_string();
        let sel = e.selected_range();
        if !all && !sel.is_empty() {
            return statements(&src[sel.clone()], c.engine, sel.start);
        }
        if !all {
            return lexer::statement_at(&src, c.engine, e.cursor()).map(|r| Statement { text: src[r.clone()].to_string(), offset: r.start }).into_iter().collect();
        }
        statements(&src, c.engine, 0)
    }

    /// Demande les paramètres et les confirmations, puis exécute.
    pub fn run(&mut self, all: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.running() {
            return warn(tr("Une requête est déjà en cours dans cet onglet", "A query is already running in this tab"), window, cx);
        }
        let st = self.chosen(all, cx);
        if st.is_empty() {
            return;
        }
        let this = cx.entity();
        self.prepare(st, window, cx, move |st, w, cx| this.update(cx, |t, cx| t.launch(st, w, cx)));
    }

    fn prepare(&mut self, st: Vec<Statement>, window: &mut Window, cx: &mut Context<Self>, go: impl Fn(Vec<Statement>, &mut Window, &mut App) + Clone + 'static) {
        let e = self.engine(cx);
        let cfg = core(cx).conn(&self.conn).cloned().unwrap_or_default();
        let mut names: Vec<String> = vec![];
        for s in &st {
            for n in if e == Engine::Mongo { rustquery_core::mongo_lang::params(&s.text) } else { lexer::params(&s.text, e) } {
                if !names.contains(&n) {
                    names.push(n);
                }
            }
        }
        let dangers: Vec<_> = st.iter().flat_map(|s| rustquery_core::safety::classify(&s.text, e).dangers).collect();
        let guard = move |st: Vec<Statement>, window: &mut Window, cx: &mut App| {
            if dangers.is_empty() || cfg.read_only {
                return go(st, window, cx);
            }
            let text = dangers.iter().map(|d| d.message()).collect::<Vec<_>>().join("\n");
            let go = go.clone();
            let title = tr("Confirmer l'exécution", "Confirm execution");
            if cfg.env == Env::Production {
                let mut w: Vec<&str> = dangers.iter().map(|d| d.object.as_str()).filter(|o| !o.is_empty()).collect();
                w.dedup();
                let word = if w.is_empty() { cfg.label() } else { w.join(", ") };
                confirm_typed(title, format!("{} : {}\n\n{text}", tr("Vous êtes en production", "You are in production"), cfg.label()), word, window, cx, move |w, cx| go(st.clone(), w, cx));
            } else {
                confirm(title, text, tr("Exécuter", "Run"), true, window, cx, move |w, cx| go(st.clone(), w, cx), |_, _| {});
            }
        };
        if names.is_empty() {
            // Différé : cet onglet est en cours de mise à jour.
            return window.defer(cx, move |w, cx| guard(st, w, cx));
        }
        self.ask_params(names, window, cx, move |w, cx| guard(st.clone(), w, cx));
    }

    /// Valeurs des `:param` (REQ-09).
    fn ask_params(&mut self, names: Vec<String>, window: &mut Window, cx: &mut Context<Self>, go: impl Fn(&mut Window, &mut App) + 'static) {
        let rows: Vec<(String, Entity<InputState>, Rc<std::cell::Cell<bool>>)> = names
            .into_iter()
            .map(|n| {
                let old = self.params.get(&n).cloned();
                let null = matches!(old, Some(None));
                (n, text(old.flatten().unwrap_or_default(), "", window, cx), Rc::new(std::cell::Cell::new(null)))
            })
            .collect();
        let this = cx.entity();
        let go = Rc::new(go);
        let rows = Rc::new(rows);
        let done: Rc<dyn Fn(&mut Window, &mut App)> = {
            let rows = rows.clone();
            Rc::new(move |window, cx| {
                window.close_dialog(cx);
                this.update(cx, |t, cx| {
                    for (n, i, null) in rows.iter() {
                        t.params.insert(n.clone(), (!null.get()).then(|| val(i, cx)));
                    }
                });
                let go = go.clone();
                window.defer(cx, move |w, cx| go(w, cx));
            })
        };
        for (_, i, _) in rows.iter() {
            let d = done.clone();
            window.subscribe(i, cx, move |_, e: &InputEvent, w, cx| if matches!(e, InputEvent::PressEnter { .. }) { d(w, cx) }).detach();
        }
        let once = std::cell::Cell::new(true);
        dialog(window, cx, move |d, window, cx| {
            if once.replace(false) {
                rows[0].1.update(cx, |i, cx| i.focus(window, cx));
            }
            let done = done.clone();
            d.title(tr("Paramètres de la requête", "Query parameters")).w(px(520.)).child(
                v_flex()
                    .gap_2()
                    .children(rows.iter().enumerate().map(|(k, (n, i, null))| {
                        let null = null.clone();
                        field(format!(":{n}"), h_flex().gap_2().child(div().flex_1().child(Input::new(i).small().disabled(null.get()))).child(Checkbox::new(("null", k)).label("NULL").checked(null.get()).on_click(move |v: &bool, w, _| {
                            null.set(*v);
                            w.refresh();
                        })))
                    }))
                    .child(h_flex().justify_end().gap_2().pt_2().child(Button::new("no").small().label(tr("Annuler", "Cancel")).on_click(|_, w, cx| w.close_dialog(cx))).child(Button::new("ok").small().primary().label(tr("Exécuter", "Run")).on_click(move |_, w, cx| done(w, cx)))),
            )
        });
    }

    fn with_runner(&mut self, window: &mut Window, cx: &mut Context<Self>, f: impl FnOnce(&mut Self, Arc<Runner>, &mut Window, &mut Context<Self>) + 'static) {
        let this = cx.entity();
        let id = self.conn.clone();
        window.defer(cx, move |window, cx| {
            with_session(&id, window, cx, move |s, window, cx| {
                this.update(cx, |t, cx| {
                    // Session rouverte ou base changée : nouvelle connexion dédiée.
                    if t.runner.as_ref().is_none_or(|r| !Arc::ptr_eq(&r.session, &s)) {
                        t.attach(&s, window, cx);
                        t.runner = Some(Runner::new(s, t.db.clone(), t.schema.clone()));
                    }
                    let r = t.runner.clone().unwrap();
                    r.set_manual(t.manual);
                    let set = &core(cx).set;
                    r.stop_on_error.store(set.stop_on_error, Ordering::Relaxed);
                    r.max_rows.store(set.max_rows, Ordering::Relaxed);
                    f(t, r, window, cx);
                })
            })
        });
    }

    fn launch(&mut self, st: Vec<Statement>, window: &mut Window, cx: &mut Context<Self>) {
        self.with_runner(window, cx, move |t, r, window, cx| {
            let sql = st.iter().map(|s| s.text.as_str()).collect::<Vec<_>>().join(";\n");
            let ex = r.execute(st, t.params.clone());
            t.shown.retain(|s| s.pinned);
            t.compared = None;
            t.state = ExecState::default();
            t.exec = Some(ex.clone());
            t.pane = Pane::Result(t.shown.len());
            let mut last = 0;
            let end = ex.ended.clone();
            poll_or(window, cx, 40, move || end.clone().cancelled_owned(), move |t: &mut Self, window, cx| {
                // Une autre exécution a pris la place.
                if t.exec.as_ref().is_none_or(|e| !Arc::ptr_eq(e, &ex)) {
                    return false;
                }
                t.state = ex.snapshot();
                t.sync(&mut last, window, cx);
                if t.state.done {
                    t.exec = None;
                    t.finished(&sql, window, cx);
                }
                !t.state.done
            });
            cx.notify();
        });
    }

    /// Crée les grilles des nouveaux résultats et prévient celles qui grandissent.
    fn sync(&mut self, last: &mut usize, window: &mut Window, cx: &mut Context<Self>) {
        let e = self.engine(cx);
        let kept = self.shown.iter().filter(|s| s.pinned).count();
        while *last < self.state.results.len() {
            let set = self.state.results[*last].clone();
            *last += 1;
            // Au-delà de cent résultats, l'écran n'a plus de sens : les messages suffisent.
            if *last > 100 {
                continue;
            }
            let docs = (e == Engine::Mongo).then(|| cx.new(|cx| Docs::new(window, cx)));
            if let Some(d) = &docs {
                self._subs.push(cx.observe(d, |_, _, cx| cx.notify()));
            }
            let grid = cx.new(|cx| Grid::new(e, set, window, cx));
            self._subs.push(cx.subscribe_in(&grid, window, |_, g, ev: &GridEvent, window, cx| {
                if let GridEvent::View { row, col } = ev {
                    let (g, r, c) = (g.clone(), *row, *col);
                    window.defer(cx, move |w, cx| crate::grid::view_cell(&g, r, c, w, cx));
                }
            }));
            self.shown.push(Shown { label: format!("{} {}", tr("Résultat", "Result"), *last).into(), grid, docs, pinned: false, loaded: false });
        }
        for s in &mut self.shown[kept.min(*last)..] {
            if s.pinned {
                continue;
            }
            s.grid.update(cx, |g, cx| g.grew(cx));
            let set = s.grid.read(cx).data(cx).set.clone();
            if let Some(d) = s.docs.as_ref().filter(|_| !s.loaded && set.complete()) {
                s.loaded = true;
                d.update(cx, |d, cx| d.load(&set, window, cx));
            }
        }
        if self.state.done && self.state.results.is_empty() {
            self.pane = Pane::Messages;
        }
    }

    fn finished(&mut self, sql: &str, window: &mut Window, cx: &mut Context<Self>) {
        let s = &self.state;
        if let Some(e) = s.error.clone() {
            self.pane = Pane::Messages;
            if let (Some(p), true) = (e.position, e.kind != ErrKind::Cancelled) {
                // L'erreur est soulignée là où le serveur la situe (REQ-05).
                let (ed, msg) = (self.code.clone(), e.message.clone());
                ed.update(cx, |c, cx| {
                    let src = c.text(cx);
                    let p = src.floor_char_boundary(p.min(src.len()));
                    let end = p + src[p..].find(|c: char| !(c.is_alphanumeric() || c == '_')).unwrap_or(src.len() - p).max(1);
                    c.diagnose(vec![(p..src.ceil_char_boundary(end.min(src.len())), msg, true)], cx);
                });
            }
        }
        let name = core(cx).conn(&self.conn).map(|c| c.label()).unwrap_or_default();
        let h = HistoryItem { id: 0, conn_id: self.conn.clone(), conn_name: name, db: self.db.clone(), sql: sql.chars().take(200_000).collect(), at: rustquery_core::store::now(), ms: s.elapsed.as_millis() as i64, rows: if s.rows > 0 { s.rows as i64 } else { s.affected as i64 }, error: s.error.as_ref().map(|e| e.message.clone()) };
        let st = core(cx).store.clone();
        runtime().spawn_blocking(move || st.add_history(&h).ok());
        // Une création ou une suppression change l'arbre et la complétion.
        let e = self.engine(cx);
        if self.state.error.is_none() {
            let up = sql.to_uppercase();
            if ["CREATE ", "DROP ", "ALTER ", "CREATEINDEX", "CREATECOLLECTION", "RENAME"].iter().any(|k| up.contains(k)) && rustquery_core::safety::classify(sql, e).write {
                let (c, d) = (self.conn.clone(), self.db.clone());
                if let Some(s) = core(cx).sessions.get(&c).cloned() {
                    s.refresh(&d);
                    self.attach(&s, window, cx);
                }
                window.defer(cx, move |w, cx| {
                    let t = ws(cx).read(cx).tree.clone();
                    t.update(cx, |t, cx| t.refresh_db(&c, &d, w, cx));
                });
            }
        }
    }

    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        if let Some(e) = &self.exec {
            e.cancel.cancel();
        }
        if let Some(c) = &self.planning {
            c.cancel();
        }
        cx.notify();
    }

    fn end_transaction(&mut self, commit: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(r) = self.runner.clone() else { return };
        bg(window, cx, async move { if commit { r.commit().await } else { r.rollback().await } }, move |_: &mut Self, r, window, cx| match r {
            Ok(()) => toast(if commit { tr("Transaction validée", "Transaction committed") } else { tr("Transaction annulée", "Transaction rolled back") }, window, cx),
            Err(e) => show_error("Transaction", &e, window, cx),
        });
    }

    /// Plan d'exécution ; `real` exécute la requête, et annule ses écritures (REQ-12).
    fn explain(&mut self, real: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.running() {
            return;
        }
        let Some(s) = self.chosen(false, cx).into_iter().next() else { return };
        let this = cx.entity();
        self.prepare(vec![s], window, cx, move |st, w, cx| {
            this.update(cx, |t, cx| {
                t.with_runner(w, cx, move |t, r, window, cx| {
                    let stop = CancellationToken::new();
                    t.planning = Some(stop.clone());
                    let p = t.params.clone();
                    let sql = st[0].text.clone();
                    bg(
                        window,
                        cx,
                        async move {
                            let mut c = r.session.connect(&r.db).await?;
                            let e = r.session.engine();
                            if e == Engine::Postgres && !r.schema.is_empty() {
                                c.exec(format!("SET search_path TO {}, public", e.quote(&r.schema)).into()).await?;
                            }
                            rustquery_core::plan::explain(&mut *c, e, &sql, &p, real, &stop).await
                        },
                        |t: &mut Self, r, window, cx| {
                            t.planning = None;
                            match r {
                                Ok(p) => {
                                    t.plan = Some(Arc::new(p));
                                    t.pane = Pane::Plan;
                                }
                                Err(e) => show_error(tr("Plan d'exécution", "Execution plan"), &e, window, cx),
                            }
                        },
                    );
                    cx.notify();
                })
            })
        });
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sql = self.code.read(cx).text(cx);
        let put = |t: &mut Self, q: SavedQuery, window: &mut Window, cx: &mut Context<Self>| {
            if let Err(e) = core(cx).store.save_query(&q) {
                return show_error(tr("Enregistrement", "Save"), &e, window, cx);
            }
            t.name = q.name.clone();
            t.clean = q.sql.clone();
            t.saved = Some(q);
            touch(cx);
            toast(tr("Requête enregistrée", "Query saved"), window, cx);
        };
        if let Some(q) = self.saved.clone() {
            return put(self, SavedQuery { sql, db: self.db.clone(), schema: self.schema.clone(), ..q }, window, cx);
        }
        let this = cx.entity();
        let name = self.name.clone();
        ask_text(tr("Enregistrer la requête", "Save query"), tr("Nom de la requête", "Query name"), name, window, cx, move |n, w, cx| {
            let sql = sql.clone();
            this.update(cx, |t, cx| put(t, SavedQuery { id: uuid(), conn_id: t.conn.clone(), db: t.db.clone(), schema: t.schema.clone(), name: n, sql }, w, cx))
        });
    }

    fn rewrite(&mut self, f: fn(&str, Engine) -> String, window: &mut Window, cx: &mut Context<Self>) {
        self.code.update(cx, |c, cx| {
            let e = c.engine;
            let ed = c.editor.read(cx);
            let sel = ed.selected_range();
            let src = ed.value().to_string();
            if sel.is_empty() {
                c.set_text(&f(&src, e), window, cx);
            } else {
                c.insert(&f(&src[sel], e), window, cx);
            }
        });
    }

    fn assistant(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let st = self.chosen(false, cx).into_iter().next().map(|s| s.text).unwrap_or_default();
        let (c, d, s, page) = (self.conn.clone(), self.db.clone(), self.schema.clone(), cx.entity().downgrade());
        window.defer(cx, move |w, cx| crate::builder::open(&c, &d, &s, &st, Some(page), w, cx));
    }

    fn compare(&mut self, a: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Pane::Result(b) = self.pane else { return };
        let (Some(x), Some(y)) = (self.shown.get(a), self.shown.get(b)) else { return };
        let (x, y, l) = (x.grid.read(cx).data(cx).set.clone(), y.grid.read(cx).data(cx).set.clone(), x.label.clone());
        let g = y_grid(&self.shown, b);
        bg(window, cx, async move { tokio::task::spawn_blocking(move || rustquery_core::result::compare_sets(&x, &y)).await.unwrap_or_else(|e| Err(Error::invalid(e.to_string()))) }, move |t: &mut Self, r, window, cx| match r {
            Ok(c) => {
                g.update(cx, |g, cx| {
                    g.update(cx, |d| {
                        let n = d.columns.len();
                        d.marks = c.changed.iter().flat_map(|(_, r, cols)| cols.iter().map(move |k| (*r, *k))).chain(c.added.iter().flat_map(|r| (0..n).map(move |k| (*r, k)))).collect();
                    })
                });
                t.compared = Some(format!("{} {l} : {} {}, {} {}, {} {}, {} {}", tr("Par rapport à", "Compared with"), c.added.len(), tr("ajoutée(s)", "added"), c.removed.len(), tr("disparue(s)", "removed"), c.changed.len(), tr("modifiée(s)", "changed"), c.same, tr("identique(s)", "identical")).into());
            }
            Err(e) => show_error(tr("Comparaison", "Comparison"), &e, window, cx),
        });
    }

    fn export(&mut self, f: rustquery_core::export::Format, window: &mut Window, cx: &mut Context<Self>) {
        let Pane::Result(i) = self.pane else { return };
        let Some(s) = self.shown.get(i) else { return };
        let set = s.grid.read(cx).data(cx).set.clone();
        crate::tools::export_result(set, self.engine(cx), f, window, cx);
    }

    fn breadcrumb(&self, cx: &Context<Self>) -> gpui::Div {
        let c = core(cx);
        let Some(cfg) = c.conn(&self.conn) else { return div() };
        let s = c.sessions.get(&self.conn);
        let sep = || Icon::new(I::ChevronRight).xsmall().text_color(cx.theme().muted_foreground);
        let dbs: Vec<(Str, String)> = ws_dbs(&self.conn, &self.db, cx).into_iter().map(|d| (d.clone().into(), d)).collect();
        let schemas: Vec<(Str, String)> = s.and_then(|s| s.cached_schemas(&self.db)).map(|v| v.iter().map(|x| (x.clone().into(), x.clone())).collect()).unwrap_or_default();
        let (t1, t2) = (cx.entity(), cx.entity());
        let crumb = |id: &'static str, cur: &str, opts: Vec<(Str, String)>, f: Box<dyn Fn(String, &mut Window, &mut App)>| {
            let f = Rc::new(f);
            let cur: Str = if cur.is_empty() { "—".into() } else { cur.to_string().into() };
            Button::new(id).small().ghost().label(cur.clone()).dropdown_menu(move |m, _, _| {
                opts.iter().fold(m.scrollable(true).max_h(px(360.)), |m, (l, v)| {
                    let (f, v) = (f.clone(), v.clone());
                    m.item(PopupMenuItem::new(l.clone()).checked(*l == cur).on_click(move |_, w, cx| f(v.clone(), w, cx)))
                })
            })
        };
        h_flex()
            .gap_0p5()
            .child(div().size(px(8.)).rounded_full().bg(conn_color(cfg, cx)))
            .child(div().px_1().child(cfg.label()))
            .child(sep())
            .child(crumb("db", &self.db, dbs, Box::new(move |d, w, cx| t1.update(cx, |t, cx| t.move_to(d, String::new(), w, cx)))))
            .when(cfg.engine.has_schemas(), |d| d.child(sep()).child(crumb("schema", &self.schema, schemas, Box::new(move |s, w, cx| t2.update(cx, |t, cx| t.move_to(t.db.clone(), s, w, cx))))))
    }

    fn toolbar(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let run = self.running();
        let e = self.engine(cx);
        let this = cx.entity();
        let act = |f: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            let this = this.clone();
            move |w: &mut Window, cx: &mut App| this.update(cx, |t, cx| f(t, w, cx))
        };
        let (r1, r2) = (act(|t, w, cx| t.run(false, w, cx)), act(|t, w, cx| t.run(true, w, cx)));
        let (e1, e2) = (act(|t, w, cx| t.explain(false, w, cx)), act(|t, w, cx| t.explain(true, w, cx)));
        let more = {
            let (a, b, c) = (act(|t, w, cx| t.rewrite(|s, e| if e == Engine::Mongo { rustquery_core::mongo_lang::format(s) } else { lexer::format(s, e) }, w, cx)), act(|t, w, cx| t.rewrite(lexer::compact, w, cx)), act(|t, w, cx| t.save(w, cx)));
            let conn = self.conn.clone();
            let code = self.code.downgrade();
            move |m: PopupMenu, _: &mut Window, _: &mut Context<PopupMenu>| {
                let (a, b, c, conn, code) = (a.clone(), b.clone(), c.clone(), conn.clone(), code.clone());
                let _ = conn;
                m.item(item(I::TextAlignStart, tr("Mettre en forme", "Format"), a)).item(item(I::FoldVertical, tr("Compacter", "Compact"), b)).separator().item(item(I::Save, tr("Enregistrer", "Save"), c)).item(item(I::TextQuote, tr("Insérer un extrait…", "Insert snippet…"), move |w, cx| crate::tools::pick_snippet(e, code.clone(), w, cx)))
            }
        };
        let ai = {
            let this = cx.entity().downgrade();
            move |m: PopupMenu, _: &mut Window, _: &mut Context<PopupMenu>| {
                [("generate", tr("Écrire une requête…", "Write a query…")), ("explain", tr("Expliquer la requête", "Explain query")), ("fix", tr("Corriger l'erreur", "Fix error")), ("convert", tr("Convertir vers un autre moteur…", "Convert to another engine…"))].into_iter().fold(m, |m, (k, l)| {
                    let this = this.clone();
                    m.item(PopupMenuItem::new(l).on_click(move |_, w, cx| {
                        let _ = this.update(cx, |t, cx| {
                            let sql = t.chosen(false, cx).into_iter().next().map(|s| s.text).unwrap_or_default();
                            let err = t.state.error.as_ref().map(|e| e.message.clone()).unwrap_or_default();
                            let (c, code) = (t.conn.clone(), t.code.clone());
                            window_defer(w, cx, move |w, cx| crate::tools::ai::ask(k, &c, code, sql, err, w, cx));
                        });
                    }))
                })
            }
        };
        let pending = self.runner.as_ref().is_some_and(|r| r.pending());
        bar(cx)
            .child(Button::new("run").small().primary().icon(Icon::new(I::Play)).label(tr("Exécuter", "Run")).disabled(run).tooltip(format!("{} · {}", tr("Sélection ou instruction sous le curseur", "Selection or statement at cursor"), crate::cmd::pretty(&crate::cmd::key_of("run_current", cx)))).on_click(move |_, w, cx| r1(w, cx)))
            .child(icon_btn("all", I::ListVideo, format!("{} · {}", tr("Exécuter tout", "Run all"), crate::cmd::pretty(&crate::cmd::key_of("run_all", cx)))).disabled(run).on_click(move |_, w, cx| r2(w, cx)))
            // Toujours actif pendant une requête (PER-08).
            .when(run, |d| d.child(Button::new("cancel").small().danger().icon(Icon::new(I::Square)).label(tr("Annuler", "Cancel")).on_click(cx.listener(|t, _, _, cx| t.cancel(cx)))))
            .child(tool("assistant", I::WandSparkles, "Assistant").on_click(cx.listener(|t, _, w, cx| t.assistant(w, cx))))
            .child(tool("explain", I::Workflow, tr("Expliquer", "Explain")).disabled(run).dropdown_caret(true).dropdown_menu(move |m, _, _| {
                let (a, b) = (e1.clone(), e2.clone());
                m.item(PopupMenuItem::new(tr("Plan estimé", "Estimated plan")).on_click(move |_, w, cx| a(w, cx))).item(PopupMenuItem::new(tr("Plan réel (exécute la requête)", "Actual plan (runs the query)")).on_click(move |_, w, cx| b(w, cx)))
            }))
            .child(tool("ai", I::Sparkles, tr("IA", "AI")).dropdown_caret(true).dropdown_menu(ai))
            .child(icon_btn("more", I::Ellipsis, tr("Autres actions", "More actions")).dropdown_menu(more))
            .child(self.breadcrumb(cx))
            .child(div().flex_1())
            .when(e.is_sql(), |d| {
                d.child(Switch::new("tx").small().checked(!self.manual).label(tr("Validation auto", "Auto-commit")).disabled(run || pending).on_click(cx.listener(|t, v: &bool, _, cx| {
                    t.manual = !*v;
                    if let Some(r) = &t.runner {
                        r.set_manual(t.manual);
                    }
                    cx.notify();
                })))
            })
            .when(pending || self.manual, |d| {
                d.child(Button::new("commit").small().success().label(tr("Valider", "Commit")).disabled(run || !pending).on_click(cx.listener(|t, _, w, cx| t.end_transaction(true, w, cx)))).child(Button::new("rollback").small().label(tr("Annuler la transaction", "Roll back")).disabled(run || !pending).on_click(cx.listener(|t, _, w, cx| t.end_transaction(false, w, cx))))
            })
    }

    fn results_bar(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let this = cx.entity();
        let tab = |id: gpui::ElementId, l: Str, p: Pane| {
            Button::new(id).small().ghost().label(l).selected(self.pane == p).on_click(cx.listener(move |t, _, _, cx| {
                t.pane = p;
                cx.notify();
            }))
        };
        let cur = match self.pane {
            Pane::Result(i) => self.shown.get(i).map(|s| (i, s)),
            _ => None,
        };
        let errs = self.state.messages.iter().filter(|m| m.error).count();
        let msg: Str = if errs > 0 { format!("Messages ({errs})").into() } else { "Messages".into() };
        let pins: Vec<(usize, Str)> = self.shown.iter().enumerate().filter(|(i, s)| s.pinned && cur.is_none_or(|c| c.0 != *i)).map(|(i, s)| (i, s.label.clone())).collect();
        h_flex()
            .flex_shrink_0()
            .px_2()
            .py_1()
            .gap_1()
            .flex_wrap()
            .border_b_1()
            .border_color(cx.theme().border)
            .children(self.shown.iter().enumerate().map(|(i, s)| tab(("r", i).into(), if s.pinned { format!("📌 {}", s.label).into() } else { s.label.clone() }, Pane::Result(i))))
            .child(tab("m".into(), msg, Pane::Messages))
            .child(Button::new("h").small().ghost().label(tr("Historique", "History")).on_click(|_, w, cx| crate::cmd::run("history", w, cx)))
            .when(self.plan.is_some(), |d| d.child(tab("p".into(), "Plan".into(), Pane::Plan)))
            .when_some(cur, |d, (i, s)| {
                let pinned = s.pinned;
                let g = s.grid.clone();
                let g2 = s.grid.clone();
                let t = this.clone();
                d.child(Button::new("export").small().ghost().label(tr("Exporter", "Export")).dropdown_caret(true).dropdown_menu(move |m, _, _| {
                    rustquery_core::export::Format::ALL.into_iter().fold(m, |m, f| {
                        let t = t.clone();
                        m.item(PopupMenuItem::new(f.label()).on_click(move |_, w, cx| t.update(cx, |t, cx| t.export(f, w, cx))))
                    })
                }))
                .child(div().flex_1())
                .when_some(s.docs.as_ref(), |d, x| d.child(Docs::switch(x, cx)))
                .child(icon_btn("pin", if pinned { I::PinOff } else { I::Pin }, if pinned { tr("Détacher le résultat", "Unpin result") } else { tr("Épingler le résultat", "Pin result") }).on_click(cx.listener(move |t, _, _, cx| {
                    if let Some(s) = t.shown.get_mut(i) {
                        s.pinned = !s.pinned;
                        s.label = if s.pinned { chrono::Local::now().format("%H:%M:%S").to_string().into() } else { format!("{} {}", tr("Résultat", "Result"), i + 1).into() };
                    }
                    cx.notify();
                })))
                .when(!pins.is_empty(), |d| {
                    let t = this.clone();
                    d.child(tool("compare", I::GitCompare, tr("Comparer", "Compare")).dropdown_menu(move |m, _, _| {
                        pins.iter().fold(m, |m, (i, l)| {
                            let (t, i) = (t.clone(), *i);
                            m.item(PopupMenuItem::new(l.clone()).on_click(move |_, w, cx| t.update(cx, |t, cx| t.compare(i, w, cx))))
                        })
                    }))
                })
                .child(icon_btn("find", I::Search, tr("Rechercher", "Find")).on_click(move |_, w, cx| g.update(cx, |g, cx| g.open_find(w, cx))))
                .child(icon_btn("cols", I::Columns3Cog, tr("Colonnes", "Columns")).dropdown_menu(move |m, _, cx| Grid::columns_menu(&g2, m, cx)))
            })
    }

    fn messages(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let msgs = Arc::new(self.state.messages.clone());
        let mut col = v_flex().id("messages").size_full().overflow_y_scroll().p_3().gap_2().text_sm();
        if self.state.done && msgs.is_empty() {
            col = col.child(note(tr("Terminé sans message.", "Finished with no message."), cx));
        }
        if msgs.len() > 1000 {
            col = col.child(note(format!("… {} {}", msgs.len() - 1000, tr("messages plus anciens non affichés", "older messages not shown")), cx));
        }
        let from = msgs.len().saturating_sub(1000);
        let (editor, pos) = (self.code.clone(), self.state.error.as_ref().and_then(|e| e.position));
        col.children(msgs[from..].iter().map(|m| if m.error { banner(m.text.clone(), true, cx) } else { div().whitespace_normal().child(m.text.clone()) })).when_some(pos, |d, p| {
            d.child(h_flex().child(Button::new("goto").small().outline().label(tr("Aller à l'erreur", "Go to error")).on_click(move |_, w, cx| {
                editor.update(cx, |c, cx| {
                    c.editor.update(cx, |e, cx| {
                        let p = e.text().offset_to_position(p.min(e.text().len()));
                        e.set_cursor_position(p, w, cx);
                        e.focus(w, cx);
                    })
                })
            })))
        })
    }
}

fn y_grid(v: &[Shown], i: usize) -> Entity<Grid> {
    v[i].grid.clone()
}

fn window_defer(w: &mut Window, cx: &mut App, f: impl FnOnce(&mut Window, &mut App) + 'static) {
    w.defer(cx, f)
}

pub fn uuid() -> String {
    Connection::default().id
}

/// Bases connues d'une connexion, telles que listées par l'arbre.
pub fn ws_dbs(conn: &str, current: &str, cx: &App) -> Vec<String> {
    let mut v = core(cx).ws.as_ref().map(|w| w.read(cx).tree.read(cx).databases(conn)).unwrap_or_default();
    if v.is_empty() && !current.is_empty() {
        v.push(current.into());
    }
    v
}

/// Arbre du plan, avec la part de chaque étape (REQ-12).
pub fn plan_view(p: &Plan, cx: &App) -> impl IntoElement + use<> {
    let flat = p.flat();
    let raw = p.raw.clone();
    let n = |v: Option<f64>| v.map(|v| count(v.max(0.) as u64)).unwrap_or("—".into());
    let head = |w: f32, t: &str| div().w(px(w)).flex_shrink_0().text_right().child(t.to_string());
    v_flex()
        .id("plan")
        .size_full()
        .overflow_y_scroll()
        .p_2()
        .gap_1()
        .text_sm()
        .children(p.advice.iter().map(|a| banner(a.clone(), false, cx)))
        .child(
            h_flex()
                .px_2()
                .gap_3()
                .text_color(cx.theme().muted_foreground)
                .child(div().flex_1().child(tr("Étape", "Step")))
                .child(head(120., tr("Part", "Share")))
                .child(head(100., tr("Prévues", "Estimated")))
                .child(head(100., tr("Lues", "Actual")))
                .child(head(90., tr("Temps", "Time")))
                .child(head(100., tr("Coût", "Cost")))
                .child(Button::new("raw").xsmall().ghost().label(tr("Copier le plan brut", "Copy raw plan")).on_click(move |_, _, cx| copy_text(raw.clone(), cx))),
        )
        .children(flat.into_iter().map(|(d, x)| {
            // Une étape coûteuse se voit d'un coup d'œil.
            let c = if x.share > 0.5 { cx.theme().danger } else if x.share > 0.2 { cx.theme().warning } else { cx.theme().info };
            v_flex()
                .px_2()
                .py_1()
                .rounded(cx.theme().radius)
                .when(x.share > 0.2, |e| e.bg(c.opacity(0.08)))
                .child(
                    h_flex()
                        .gap_3()
                        .child(h_flex().flex_1().min_w_0().gap_2().pl(px(d as f32 * 20.)).child(Icon::new(I::CornerDownRight).xsmall().text_color(cx.theme().muted_foreground)).child(div().truncate().font_semibold().child(x.op.clone())).child(div().truncate().child(x.target.clone())))
                        .child(h_flex().w(px(120.)).flex_shrink_0().gap_2().child(div().flex_1().h(px(6.)).rounded_full().bg(cx.theme().muted).child(div().h_full().rounded_full().bg(c).w(relative(x.share.clamp(0., 1.) as f32)))).child(format!("{:.0} %", x.share * 100.)))
                        .child(head(100., &n(x.est_rows)))
                        .child(head(100., &n(x.rows)))
                        .child(head(90., &x.ms.map(|m| format!("{m:.1} ms")).unwrap_or("—".into())))
                        .child(head(100., &format!("{:.1}", x.total)))
                        .child(div().w(px(130.)).flex_shrink_0()),
                )
                .when(!x.detail.is_empty(), |e| e.child(div().pl(px(d as f32 * 20. + 22.)).text_xs().text_color(cx.theme().muted_foreground).whitespace_normal().child(x.detail.clone())))
                .children(x.warnings.iter().map(|w| h_flex().pl(px(d as f32 * 20. + 22.)).gap_1().text_xs().text_color(cx.theme().warning).child(Icon::new(I::TriangleAlert).xsmall()).child(w.clone())))
        }))
}

impl Page for QueryPage {
    fn title(&self, _: &App) -> Str {
        self.name.clone().into()
    }
    fn icon(&self) -> I {
        I::FileCode
    }
    fn conn(&self) -> Option<String> {
        Some(self.conn.clone())
    }
    fn place(&self, _: &App) -> (String, String) {
        (self.db.clone(), self.schema.clone())
    }
    fn dirty(&self, cx: &App) -> bool {
        let t = self.code.read(cx).editor.read(cx).text();
        !(t.len() == 0 && self.saved.is_none()) && (t.len() != self.clean.len() || *t != self.clean.as_str())
    }
    fn saved(&self, cx: &App) -> Option<Saved> {
        Some(Saved { kind: "query".into(), conn: self.conn.clone(), db: self.db.clone(), schema: self.schema.clone(), name: self.name.clone(), text: self.code.read(cx).text(cx), json: serde_json::json!({ "clean": self.clean, "saved": self.saved.as_ref().map(|q| &q.id) }), ..Default::default() })
    }
    fn key(&self) -> String {
        self.saved.as_ref().map(|q| format!("query:{}", q.id)).unwrap_or_default()
    }
    fn status(&self, cx: &App) -> Vec<Str> {
        let mut v: Vec<Str> = vec![];
        if self.runner.as_ref().is_some_and(|r| r.pending()) {
            v.push(tr("Transaction ouverte", "Open transaction").into());
        }
        if self.planning.is_some() {
            v.push(tr("Calcul du plan…", "Planning…").into());
        }
        if self.exec.is_some() {
            v.push(tr("Exécution…", "Running…").into());
        }
        let n = match self.pane {
            Pane::Result(i) => self.shown.get(i).map(|s| s.grid.read(cx).data(cx).set.len()),
            _ => None,
        };
        if let Some(n) = n {
            v.push(format!("{} {}", count(n as u64), if n > 1 { tr("lignes", "rows") } else { tr("ligne", "row") }).into());
        }
        if self.exec.is_some() || self.state.done {
            v.push(ms(self.state.elapsed.as_millis()).into());
        }
        v
    }
    fn on(&mut self, c: Cmd, window: &mut Window, cx: &mut Context<Self>) {
        match c {
            Cmd::RunAll => self.run(true, window, cx),
            Cmd::RunCurrent => self.run(false, window, cx),
            Cmd::Cancel => self.cancel(cx),
            Cmd::Explain => self.explain(false, window, cx),
            Cmd::Assistant => self.assistant(window, cx),
            Cmd::Save => self.save(window, cx),
            Cmd::Format => self.rewrite(|s, e| if e == Engine::Mongo { rustquery_core::mongo_lang::format(s) } else { lexer::format(s, e) }, window, cx),
            Cmd::Compact => self.rewrite(lexer::compact, window, cx),
            Cmd::Commit => self.end_transaction(true, window, cx),
            Cmd::Rollback => self.end_transaction(false, window, cx),
            Cmd::Refresh => {
                if let Some(s) = core(cx).sessions.get(&self.conn).cloned() {
                    s.refresh(&self.db);
                    self.attach(&s, window, cx);
                }
            }
            Cmd::Find => {
                if let Pane::Result(i) = self.pane {
                    if let Some(s) = self.shown.get(i) {
                        s.grid.update(cx, |g, cx| g.open_find(window, cx));
                    }
                }
            }
            Cmd::Focus => self.code.update(cx, |c, cx| c.editor.update(cx, |e, cx| e.focus(window, cx))),
            Cmd::Apply => {}
        }
    }
    fn closing(&mut self, cx: &mut Context<Self>) {
        self.cancel(cx);
    }
}

impl Render for QueryPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let has = !self.shown.is_empty() || self.state.done || self.exec.is_some() || self.plan.is_some();
        let body = match self.pane {
            Pane::Result(i) => match self.shown.get(i) {
                Some(s) => match s.docs.as_ref().filter(|d| d.read(cx).how != How::Grid) {
                    Some(d) => d.clone().into_any_element(),
                    None => s.grid.clone().into_any_element(),
                },
                None if self.exec.is_some() => v_flex().size_full().items_center().justify_center().gap_2().child(Spinner::new()).child(note(ms(self.state.elapsed.as_millis()), cx)).into_any_element(),
                None => div().p_4().child(note(tr("Aucun résultat.", "No result."), cx)).into_any_element(),
            },
            Pane::Messages => self.messages(cx).into_any_element(),
            Pane::Plan => match &self.plan {
                Some(p) => plan_view(p, cx).into_any_element(),
                None => div().into_any_element(),
            },
        };
        let compared = self.compared.clone();
        let bottom = v_flex().size_full().child(self.results_bar(cx)).when_some(compared, |d, c| d.child(banner(c, false, cx))).child(div().flex_1().min_h_0().child(body));
        v_flex().size_full().child(self.toolbar(cx)).child(div().flex_1().min_h_0().child(if has {
            v_resizable("query").child(resizable_panel().size(px(260.)).child(self.code.clone())).child(resizable_panel().child(bottom)).into_any_element()
        } else {
            self.code.clone().into_any_element()
        }))
    }
}
