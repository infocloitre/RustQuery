use crate::prelude::*;
use crate::query::{Code, QueryPage};
pub mod ai { use super::*; pub fn ask(_: &str, _: &str, _: Entity<Code>, _: String, _: String, _: &mut Window, _: &mut App) {} }
pub fn run(id: &str, window: &mut Window, cx: &mut App) {
    if id == "new_query" { if let Some((c, d, s)) = ws(cx).read(cx).target(cx) { crate::query::open(&c, &d, &s, "", false, window, cx); } }
}
pub fn reopen(s: &Saved, window: &mut Window, cx: &mut App) -> Option<std::rc::Rc<dyn crate::workspace::AnyPage>> {
    let mut ok = None;
    if s.kind == "query" && core(cx).conn(&s.conn).is_some() { ok = Some(cx.new(|cx| QueryPage::restore(s, window, cx).unwrap())); }
    ok.map(|e| std::rc::Rc::new(e) as _)
}
pub fn open_object(_: &str, _: &str, _: &DbObject, _: &mut Window, _: &mut App) {}
pub fn open_definition(_: &str, _: &str, _: &DbObject, _: &mut Window, _: &mut App) {}
pub fn node_menu(_: &crate::tree::Node, _: &str, m: PopupMenu, _: &App) -> PopupMenu { m }
pub fn connect(_: &str, _: &mut Window, _: &mut App) {}
pub fn export_result(_: Arc<rustquery_core::result::ResultSet>, _: Engine, _: rustquery_core::export::Format, _: &mut Window, _: &mut App) {}
pub fn pick_snippet(_: Engine, _: WeakEntity<Code>, _: &mut Window, _: &mut App) {}
