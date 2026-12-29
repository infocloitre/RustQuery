//! Débogueur PL/pgSQL, avec l'extension pldbgapi (OUT-12).
//! Une connexion exécute la fonction, une seconde la pilote.

use crate::driver::{Conn, Event};
use crate::*;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Over,
    Into,
    Continue,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Variable {
    pub name: String,
    /// Argument de la fonction, sinon variable locale.
    pub argument: bool,
    pub line: i64,
    pub type_name: String,
    pub value: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Frame {
    pub level: i64,
    pub function: String,
    pub oid: i64,
    pub line: i64,
    pub args: String,
}

#[derive(Clone, Debug, Default)]
pub struct State {
    pub stack: Vec<Frame>,
    pub variables: Vec<Variable>,
    /// Code de la fonction arrêtée ; la ligne 1 est la première du corps.
    pub source: String,
    pub breakpoints: Vec<i64>,
}

#[derive(Debug)]
pub enum Stop {
    /// Arrêté sur une ligne.
    At(State),
    /// Fonction terminée, avec son résultat.
    Finished(Vec<Column>, Vec<Row>),
}

type Target = tokio::task::JoinHandle<Result<(Vec<Column>, Vec<Row>)>>;

pub struct Debugger {
    ctl: Box<dyn Conn>,
    id: i64,
    target: Option<Target>,
    pub messages: Arc<Mutex<Vec<String>>>,
    /// Interrompt la fonction, même pendant un pas.
    pub cancel: CancellationToken,
}

pub enum Ready {
    Yes,
    /// `CREATE EXTENSION` reste à faire.
    Extension,
    /// Le module n'est pas chargé par le serveur ; explication à montrer.
    Server(String),
}

/// Vérifie que le serveur peut déboguer.
pub async fn ready(s: &Session, db: &str) -> Result<Ready> {
    let one = |r: Vec<Row>| r.first().map(|r| r[0].str()).unwrap_or_default();
    let have = one(s.rows(db, "SELECT count(*) FROM pg_extension WHERE extname = 'pldbgapi'").await?.1) == "1";
    let can = one(s.rows(db, "SELECT count(*) FROM pg_available_extensions WHERE name = 'pldbgapi'").await?.1) == "1";
    if !can {
        return Ok(Ready::Server(tr("L'extension pldbgapi n'est pas installée sur le serveur. Installez le paquet « pldebugger » de votre version de PostgreSQL.", "The pldbgapi extension is not installed on the server. Install the \"pldebugger\" package for your PostgreSQL version.").into()));
    }
    let lib = one(s.rows(db, "SELECT current_setting('shared_preload_libraries')").await?.1);
    if !lib.contains("plugin_debugger") {
        return Ok(Ready::Server(tr("Ajoutez plugin_debugger à shared_preload_libraries dans postgresql.conf, puis redémarrez le serveur.", "Add plugin_debugger to shared_preload_libraries in postgresql.conf, then restart the server.").into()));
    }
    Ok(if have { Ready::Yes } else { Ready::Extension })
}

/// Fonction PL/pgSQL à déboguer : oid et arguments (nom, type).
pub async fn function(s: &Session, db: &str, o: &DbObject) -> Result<(i64, Vec<(String, String)>)> {
    let q = |x: &str| Engine::Postgres.string(x);
    let r = s
        .rows(db, format!("SELECT p.oid::int8, l.lanname, coalesce(array_to_string(p.proargnames, ','), ''), coalesce((SELECT string_agg(format_type(t, NULL), '|' ORDER BY n) FROM unnest(p.proargtypes) WITH ORDINALITY x(t, n)), ''), p.prokind::text FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace JOIN pg_language l ON l.oid = p.prolang WHERE n.nspname = {} AND p.proname = {} AND ({d} = '' OR pg_get_function_identity_arguments(p.oid) = {d})", q(&o.schema), q(&o.name), d = q(&o.detail)))
        .await?
        .1;
    let r = r.first().ok_or_else(|| Error::new(ErrKind::NotFound, o.name.clone()))?;
    if r[1].str() != "plpgsql" {
        return Err(Error::unsupported(tr("Seules les fonctions PL/pgSQL se déboguent", "Only PL/pgSQL functions can be debugged")));
    }
    let names: Vec<String> = r[2].str().split(',').map(String::from).collect();
    let types = r[3].str();
    let args = types.split('|').filter(|t| !t.is_empty()).enumerate().map(|(i, t)| (names.get(i).filter(|n| !n.is_empty()).cloned().unwrap_or(format!("${}", i + 1)), t.to_string())).collect();
    Ok((r[0].i64().unwrap_or(0), args))
}

impl Debugger {
    /// Lance la fonction et s'arrête sur sa première ligne.
    pub async fn start(s: &Session, db: &str, o: &DbObject, args: &[Option<String>], breakpoints: &[i64]) -> Result<(Debugger, Stop)> {
        let e = Engine::Postgres;
        let (oid, types) = function(s, db, o).await?;
        let mut target = s.driver.connect(db, false).await?;
        let mut ctl = s.driver.connect(db, false).await?;
        // Le port du débogueur arrive par un message NOTICE : sans lui, la fonction attendrait sans fin sur le serveur.
        target.exec("SET client_min_messages = notice".into()).await?;
        target.rows(format!("SELECT plpgsql_oid_debug({oid})").into()).await?;
        let list = args.iter().zip(&types).map(|(v, t)| match v { None => format!("NULL::{}", t.1), Some(v) => format!("{}::{}", e.string(v), t.1) }).collect::<Vec<_>>().join(", ");
        let call = if o.kind == ObjectKind::Procedure { format!("CALL {}({list})", e.table(&o.schema, &o.name)) } else { format!("SELECT * FROM {}({list})", e.table(&o.schema, &o.name)) };
        let messages: Arc<Mutex<Vec<String>>> = Default::default();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<i64>();
        let cancel = CancellationToken::new();
        let (m, k) = (messages.clone(), cancel.clone());
        let mut target: Target = tokio::spawn(async move {
            let (mut cols, mut rows) = (vec![], vec![]);
            target
                .run(&call.into(), &mut |ev| {
                    match ev {
                        Event::Columns(c) => cols = c,
                        Event::Rows(r) => rows.extend(r),
                        Event::Message(x) => match x.strip_prefix("PLDBGBREAK:").and_then(|p| p.trim().parse().ok()) {
                            Some(p) => drop(tx.send(p)),
                            None => m.lock().unwrap().push(x),
                        },
                        _ => {}
                    }
                    Ok(())
                }, &k)
                .await?;
            Ok((cols, rows))
        });
        let port = tokio::select! {
            p = rx.recv() => p,
            r = &mut target => {
                let (c, r) = r.map_err(|e| Error::new(ErrKind::Other, e.to_string()))??;
                return Ok((Debugger { ctl, id: 0, target: None, messages, cancel }, Stop::Finished(c, r)));
            }
            _ = tokio::time::sleep(Duration::from_secs(15)) => None,
        };
        let Some(port) = port else {
            cancel.cancel();
            return Err(Error::new(ErrKind::Timeout, "pldbgapi"));
        };
        let id = ctl.rows(format!("SELECT pldbg_attach_to_port({port})").into()).await?[0][0].i64().unwrap_or(0);
        let mut d = Debugger { ctl, id, target: Some(target), messages, cancel };
        d.ctl.rows(format!("SELECT * FROM pldbg_wait_for_breakpoint({id})").into()).await?;
        for l in breakpoints {
            d.toggle(oid, *l, true).await?;
        }
        let st = d.state(0).await?;
        Ok((d, Stop::At(st)))
    }

    /// Avance ; rend le nouvel arrêt ou le résultat final.
    pub async fn step(&mut self, how: Step) -> Result<Stop> {
        let f = match how {
            Step::Over => "pldbg_step_over",
            Step::Into => "pldbg_step_into",
            Step::Continue => "pldbg_continue",
        };
        let Some(mut target) = self.target.take() else { return Err(Error::invalid(tr("La fonction est terminée", "The function has finished"))) };
        let q = format!("SELECT * FROM {f}({})", self.id);
        let finish = |r: std::result::Result<Result<(Vec<Column>, Vec<Row>)>, tokio::task::JoinError>| -> Result<Stop> {
            let (c, r) = r.map_err(|e| Error::new(ErrKind::Other, e.to_string()))??;
            Ok(Stop::Finished(c, r))
        };
        let stopped = tokio::select! {
            biased;
            r = &mut target => return finish(r),
            r = self.ctl.rows(q.into()) => r.is_ok(),
        };
        if stopped {
            // La cible peut finir juste après l'ordre : on lui laisse un instant.
            if let Ok(r) = tokio::time::timeout(Duration::from_millis(60), &mut target).await {
                return finish(r);
            }
            if let Ok(st) = self.state(0).await {
                if !st.stack.is_empty() {
                    self.target = Some(target);
                    return Ok(Stop::At(st));
                }
            }
        }
        finish(target.await)
    }

    /// Pile, variables et code du niveau choisi.
    pub async fn state(&mut self, frame: i64) -> Result<State> {
        let id = self.id;
        let stack: Vec<Frame> = self.ctl.rows(format!("SELECT level, targetname::text, func::oid::int8, linenumber, args FROM pldbg_get_stack({id}) ORDER BY level").into()).await?.iter().map(|r| Frame { level: r[0].i64().unwrap_or(0), function: r[1].str().split('(').next().unwrap_or("").trim_matches('"').to_string(), oid: r[2].i64().unwrap_or(0), line: r[3].i64().unwrap_or(0), args: r[4].str() }).collect();
        self.ctl.rows(format!("SELECT * FROM pldbg_select_frame({id}, {frame})").into()).await?;
        let variables = self.ctl.rows(format!("SELECT name::text, varclass::text, linenumber, format_type(dtype, NULL), value FROM pldbg_get_variables({id})").into()).await?.iter().map(|r| Variable { name: r[0].str(), argument: r[1].str() == "A", line: r[2].i64().unwrap_or(0), type_name: r[3].str(), value: r[4].str() }).collect();
        let oid = stack.iter().find(|f| f.level == frame).or(stack.first()).map(|f| f.oid).unwrap_or(0);
        let source = self.ctl.rows(format!("SELECT pldbg_get_source({id}, {oid})").into()).await?.first().map(|r| r[0].str()).unwrap_or_default();
        let breakpoints = self.ctl.rows(format!("SELECT linenumber FROM pldbg_get_breakpoints({id}) WHERE func::oid = {oid} AND linenumber > 0").into()).await?.iter().filter_map(|r| r[0].i64()).collect();
        Ok(State { stack, variables, source, breakpoints })
    }

    pub async fn toggle(&mut self, oid: i64, line: i64, on: bool) -> Result<()> {
        self.ctl.rows(format!("SELECT {}({}, {oid}, {line})", if on { "pldbg_set_breakpoint" } else { "pldbg_drop_breakpoint" }, self.id).into()).await?;
        Ok(())
    }

    /// Change une variable pendant l'arrêt.
    pub async fn set(&mut self, v: &Variable, value: &str) -> Result<()> {
        let e = Engine::Postgres;
        let r = self.ctl.rows(format!("SELECT pldbg_deposit_value({}, {}, {}, {})", self.id, e.string(&v.name), v.line, e.string(&format!("{}::{}", e.string(value), v.type_name))).into()).await?;
        if !r.first().is_some_and(|r| r[0].bool()) {
            return Err(Error::invalid(format!("{} = {value}", v.name)));
        }
        Ok(())
    }

    /// Interrompt la fonction ; ses écritures sont annulées.
    pub async fn abort(mut self) {
        if self.id != 0 {
            let _ = tokio::time::timeout(Duration::from_secs(3), self.ctl.rows(format!("SELECT pldbg_abort_target({})", self.id).into())).await;
        }
        self.cancel.cancel();
        if let Some(t) = self.target.take() {
            let _ = tokio::time::timeout(Duration::from_secs(3), t).await;
        }
    }
}
