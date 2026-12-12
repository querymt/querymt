//! `check`: the SCIP equivalence check of a move (design D3).
//!
//! The check passes when
//! * every symbol of the old index maps to exactly one symbol of the new
//!   index (planned items by the plan's module prefix, all others by name),
//!   with the same number of definitions;
//! * for every mapped symbol the number of references and the multiset of
//!   enclosing definitions (after mapping) are the same, leaving out
//!   occurrences inside `use` items on both sides;
//! * function-local symbols have the same counts per enclosing definition;
//! * the only new symbols are the modules the plan creates.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, bail};
use scip::types::Index;

use crate::index::tool_version;
use crate::plan::Plan;
use crate::scipdata::{descriptor, enclosing, is_definition, span, Span};
use crate::uses::{self, UseLines};

pub struct Side<'a> {
    pub index: &'a Index,
    pub uses: &'a UseLines,
}

/// The package name of the crate that was indexed: the one that defines the
/// root module `crate/`. Falls back to `querymt-gpui`.
fn local_package(index: &Index) -> String {
    for doc in &index.documents {
        for occ in &doc.occurrences {
            if is_definition(occ) {
                let mut it = occ.symbol.splitn(5, ' ');
                let (_, _, pkg, _, desc) = (it.next(), it.next(), it.next(), it.next(), it.next());
                if let (Some(pkg), Some("crate/")) = (pkg, desc) {
                    return pkg.to_string();
                }
            }
        }
    }
    "querymt-gpui".to_string()
}

/// Split a symbol into its package prefix (with the trailing space) and the
/// descriptor, for symbols of the indexed crate (`package`) only.
fn split_local_crate<'a>(symbol: &'a str, package: &str) -> Option<(&'a str, &'a str)> {
    if symbol.starts_with("local ") {
        return None;
    }
    let mut it = symbol.splitn(5, ' ');
    let _scheme = it.next()?;
    let _manager = it.next()?;
    let pkg = it.next()?;
    let _version = it.next()?;
    let desc = it.next()?;
    (pkg == package).then(|| (&symbol[..symbol.len() - desc.len()], desc))
}

/// Where old descriptors go. Besides what the plan names, two kinds of
/// symbol move with the item that holds them:
/// * items defined inside a moved item (a `fn label()` inside a moved
///   function: rust-analyzer gives it a module-level descriptor);
/// * impls the compiler derived for a moved type (no definition of their
///   own).
struct Mapper<'a> {
    plan: &'a Plan,
    nested: BTreeMap<String, String>,
    defined: BTreeSet<String>,
}

impl<'a> Mapper<'a> {
    fn new(plan: &'a Plan, old: &Index) -> Mapper<'a> {
        let mut defined = BTreeSet::new();
        let mut nested = BTreeMap::new();
        for doc in &old.documents {
            let mut defs: Vec<(&str, Span)> = Vec::new();
            for occ in &doc.occurrences {
                if !is_definition(occ) {
                    continue;
                }
                let Some(desc) = descriptor(&occ.symbol) else { continue };
                defined.insert(desc.to_string());
                if desc.ends_with('/') {
                    continue;
                }
                if let Some(extent) = enclosing(occ) {
                    defs.push((desc, extent));
                }
            }
            for (desc, extent) in &defs {
                if plan.map(desc).is_some() {
                    continue;
                }
                // The innermost other definition that contains this one.
                let holder = defs
                    .iter()
                    .filter(|(d, e)| d != desc && e.contains(extent) && e.lines() > extent.lines())
                    .min_by_key(|(_, e)| e.lines());
                if let Some((holder, _)) = holder {
                    if let Some((module, _)) = plan.resolve(holder) {
                        let prefix = plan.source_prefix(desc);
                        if desc.starts_with(&prefix) {
                            nested.insert((*desc).to_string(), format!("{}/{}", module.path, &desc[prefix.len()..]));
                        }
                    }
                }
            }
        }
        Mapper { plan, nested, defined }
    }

    fn desc(&self, desc: &str) -> String {
        if let Some(new) = self.plan.map(desc) {
            return new;
        }
        if let Some(new) = self.nested.get(desc) {
            return new.clone();
        }
        // `store/Count#0.`, a variant or a field: no extent of its own, it
        // follows the type that holds it.
        for (i, _) in desc.match_indices('#') {
            let parent = &desc[..=i];
            if parent.len() == desc.len() {
                continue;
            }
            if let Some(moved) = self.plan.map(parent).or_else(|| self.nested.get(parent).cloned()) {
                return format!("{moved}{}", &desc[i + 1..]);
            }
        }
        // `store/impl#[Kind][PartialEq]eq().` without a definition of its own:
        // derived for `store/Kind#`, so it follows the type.
        if !self.defined.contains(desc) {
            if let Some(i) = desc.find("impl#[") {
                let parent = &desc[..i];
                if let Some(ty) = desc[i + 6..].split(']').next() {
                    let type_desc = format!("{parent}{ty}#");
                    if let Some((module, _)) = self.plan.resolve(&type_desc) {
                        return format!("{}/{}", module.path, &desc[parent.len()..]);
                    }
                }
            }
        }
        desc.to_string()
    }

    fn symbol(&self, package: &str, symbol: &str) -> String {
        match split_local_crate(symbol, package) {
            Some((prefix, desc)) => format!("{prefix}{}", self.desc(desc)),
            None => symbol.to_string(),
        }
    }
}

/// The impl block itself (`store/impl#[AgentsStore]`, referenced by every
/// `Self` inside it) is one symbol per block; splitting a block moves its
/// references to a new symbol. Compare them without the module path.
fn canonical(symbol: &str) -> String {
    if let Some(desc) = symbol.splitn(5, ' ').nth(4) {
        if desc.ends_with(']') {
            if let Some(i) = desc.rfind("impl#[") {
                let head = &symbol[..symbol.len() - desc.len()];
                return format!("{head}{}", &desc[i..]);
            }
        }
    }
    symbol.to_string()
}

type Enclosing = Option<String>;

#[derive(Default)]
struct Facts {
    /// Definitions per symbol.
    defs: BTreeMap<String, usize>,
    /// References per symbol, by the definition that encloses them.
    refs: BTreeMap<String, BTreeMap<Enclosing, usize>>,
    /// Function-local definitions and references, by enclosing definition.
    locals: BTreeMap<Enclosing, (usize, usize)>,
}

fn facts(side: &Side) -> Facts {
    let mut out = Facts::default();
    for doc in &side.index.documents {
        let skips = side.uses.get(&doc.relative_path).cloned().unwrap_or_default();
        // Enclosing candidates: non-module, non-local definitions with an extent.
        let mut extents: Vec<(&str, Span)> = Vec::new();
        for occ in &doc.occurrences {
            if !is_definition(occ) {
                continue;
            }
            let Some(desc) = descriptor(&occ.symbol) else { continue };
            if desc.ends_with('/') {
                continue;
            }
            if let Some(extent) = enclosing(occ) {
                extents.push((desc, extent));
            }
        }
        let owner = |at: &Span| -> Enclosing {
            extents
                .iter()
                .filter(|(_, s)| s.contains(at))
                .min_by_key(|(_, s)| s.lines())
                .map(|(d, _)| (*d).to_string())
        };
        for occ in &doc.occurrences {
            let definition = is_definition(occ);
            if !definition {
                if let Some(at) = span(occ) {
                    if uses::inside(&skips, at.start.0, at.start.1) {
                        continue;
                    }
                }
            }
            let Some(at) = span(occ) else { continue };
            if occ.symbol.starts_with("local ") {
                let slot = out.locals.entry(owner(&at)).or_default();
                if definition {
                    slot.0 += 1;
                } else {
                    slot.1 += 1;
                }
            } else if definition {
                *out.defs.entry(canonical(&occ.symbol)).or_insert(0) += 1;
            } else {
                // A reference to a module outside every definition is no
                // reference of the code: in code that the build configures out,
                // rust-analyzer resolves each `self` to the enclosing module (so
                // moving that code moves the references to another module), and
                // the `use` paths are skipped above.
                if descriptor(&occ.symbol).is_some_and(|d| d.ends_with('/')) && owner(&at).is_none() {
                    continue;
                }
                *out.refs
                    .entry(canonical(&occ.symbol))
                    .or_default()
                    .entry(owner(&at))
                    .or_insert(0) += 1;
            }
        }
    }
    out
}

/// Run the check. `Err` means the comparison was refused; `Ok(problems)`
/// holds every difference found (empty when the move is equivalent).
pub fn check(before: &Side, after: &Side, plan: &Plan) -> Result<Vec<String>> {
    let (vb, va) = (tool_version(before.index)?, tool_version(after.index)?);
    if vb != va {
        bail!("refusing to compare indexes from different rust-analyzer builds: {vb} vs {va}");
    }
    if vb != plan.rust_analyzer {
        bail!("indexes were built by rust-analyzer {vb} but the plan records {}", plan.rust_analyzer);
    }

    let package = local_package(before.index);
    let mapper = Mapper::new(plan, before.index);
    let old = facts(before);
    let new = facts(after);
    let allowed: BTreeSet<&str> = plan.allow_changed.iter().map(String::as_str).collect();
    let mut problems = Vec::new();

    // Symbols and their mapping.
    let mut image: BTreeMap<String, String> = BTreeMap::new();
    let mut all_old: BTreeSet<&String> = old.defs.keys().collect();
    all_old.extend(old.refs.keys());
    for sym in all_old {
        let mapped = mapper.symbol(&package, sym);
        if let Some(prev) = image.insert(mapped.clone(), sym.clone()) {
            problems.push(format!("two old symbols map to {mapped}: {prev} and {sym}"));
        }
    }

    for (mapped, sym) in &image {
        let is_allowed = descriptor(sym).is_some_and(|d| allowed.contains(d));
        let (old_defs, new_defs) = (old.defs.get(sym).copied().unwrap_or(0), new.defs.get(mapped).copied().unwrap_or(0));
        if old_defs != new_defs {
            if !is_allowed {
                problems.push(format!("definitions of {sym}: {old_defs} before, {new_defs} after as {mapped}"));
            }
            continue;
        }
        let empty = BTreeMap::new();
        let old_refs = old.refs.get(sym).unwrap_or(&empty);
        let new_refs = new.refs.get(mapped).unwrap_or(&empty);
        // Map the old enclosing definitions through the plan.
        let mut want: BTreeMap<Enclosing, usize> = BTreeMap::new();
        for (enc, n) in old_refs {
            *want.entry(enc.as_deref().map(|d| mapper.desc(d))).or_insert(0) += n;
        }
        if &want != new_refs && !is_allowed {
            let (a, b): (usize, usize) = (want.values().sum(), new_refs.values().sum());
            let detail = if a != b {
                let differ: Vec<String> = want
                    .keys()
                    .chain(new_refs.keys())
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .filter(|k| want.get(*k) != new_refs.get(*k))
                    .map(|k| format!("{k:?} {}->{}", want.get(k).unwrap_or(&0), new_refs.get(k).unwrap_or(&0)))
                    .collect();
                format!("{a} references before, {b} after (by enclosing definition: {})", differ.join(", "))
            } else {
                let moved: Vec<String> = want
                    .iter()
                    .filter(|(k, v)| new_refs.get(*k) != Some(v))
                    .map(|(k, _)| format!("{k:?}"))
                    .collect();
                format!("{a} references, but the enclosing definitions differ at {}", moved.join(", "))
            };
            problems.push(format!("{sym} -> {mapped}: {detail}"));
        }
    }

    // New symbols: only the modules the plan creates.
    let created = created_modules(plan);
    let mut all_new: BTreeSet<&String> = new.defs.keys().collect();
    all_new.extend(new.refs.keys());
    for sym in all_new {
        if image.contains_key(sym) {
            continue;
        }
        let ok = split_local_crate(sym, &package)
            .is_some_and(|(_, d)| (d.ends_with('/') && created.contains(d)) || allowed.contains(d));
        if !ok {
            problems.push(format!("new symbol after the move: {sym}"));
        }
    }

    // Locals, per enclosing definition.
    let mut old_locals: BTreeMap<Enclosing, (usize, usize)> = BTreeMap::new();
    for (enc, counts) in &old.locals {
        let key = enc.as_deref().map(|d| mapper.desc(d));
        let slot = old_locals.entry(key).or_default();
        slot.0 += counts.0;
        slot.1 += counts.1;
    }
    if old_locals != new.locals {
        for key in old_locals.keys().chain(new.locals.keys()).collect::<BTreeSet<_>>() {
            if old_locals.get(key) != new.locals.get(key) {
                problems.push(format!(
                    "locals (definitions, references) in {key:?}: {:?} before, {:?} after",
                    old_locals.get(key),
                    new.locals.get(key)
                ));
            }
        }
    }
    Ok(problems)
}

/// Module descriptors a plan creates, with their parents (`store/types/agent/`
/// brings `store/types/` as well), and the inline modules (`tests`) that
/// wrap moved items of an inline module of the source file.
fn created_modules(plan: &Plan) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for module in &plan.module {
        for item in &module.items {
            let prefix = plan.source_prefix(item);
            let rel = item.strip_prefix(&prefix).unwrap_or(item);
            let mut path = format!("{}/", module.path);
            let segments: Vec<&str> = rel.split('/').collect();
            // every segment but the item's own name is an inline module
            for seg in &segments[..segments.len().saturating_sub(1)] {
                path.push_str(seg);
                path.push('/');
                out.insert(path.clone());
            }
        }
        let mut path = String::new();
        for part in module.path.split('/') {
            path.push_str(part);
            path.push('/');
            out.insert(path.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::Module;
    use crate::scipdata::fixture::{def, doc, index, reference};

    const RA: &str = "1.0.0";

    fn plan() -> Plan {
        Plan {
            rust_analyzer: RA.into(),
            module: vec![Module { path: "store/m".into(), items: vec!["store/foo().".into()] }],
            ..Plan::default()
        }
    }

    fn crate_symbols(index: &mut Index) {
        // The fixture package is `fixture`; the check keys on `querymt-gpui`.
        for doc in &mut index.documents {
            for occ in &mut doc.occurrences {
                occ.symbol = occ.symbol.replace("cargo fixture 0.0.0", "cargo querymt-gpui 1.0.0");
            }
        }
    }

    fn built(version: &str, docs: Vec<scip::types::Document>) -> Index {
        let mut idx = index(version, docs);
        crate_symbols(&mut idx);
        idx
    }

    /// `foo` and `bar` in store.rs, `bar` calls `foo`, one local in `bar`.
    fn before() -> Index {
        built(
            RA,
            vec![doc(
                "src/store.rs",
                vec![
                    def("store/foo().", 0, 10),
                    def("store/bar().", 12, 10),
                    reference("store/foo().", 14),
                ],
            )],
        )
    }

    fn after_moved() -> Index {
        built(
            RA,
            vec![
                doc("src/store.rs", vec![def("store/bar().", 12, 10), reference("store/m/foo().", 14)]),
                doc("src/store/m.rs", vec![def("store/m/foo().", 0, 10), def("store/m/", 0, 10)]),
            ],
        )
    }

    fn none() -> UseLines {
        UseLines::new()
    }

    fn run(b: &Index, a: &Index, bu: &UseLines, au: &UseLines, plan: &Plan) -> Result<Vec<String>> {
        check(&Side { index: b, uses: bu }, &Side { index: a, uses: au }, plan)
    }

    #[test]
    fn identical_indexes_pass() {
        let empty_plan = Plan { rust_analyzer: RA.into(), ..Plan::default() };
        let p = run(&before(), &before(), &none(), &none(), &empty_plan).unwrap();
        assert!(p.is_empty(), "{p:?}");
    }

    #[test]
    fn planned_move_passes() {
        let p = run(&before(), &after_moved(), &none(), &none(), &plan()).unwrap();
        assert!(p.is_empty(), "{p:?}");
    }

    #[test]
    fn planned_move_with_new_imports_and_reexports_passes() {
        let mut after = after_moved();
        // `use m::foo;` / `pub(crate) use m::foo;` at the top of store.rs, and an
        // import inside the new module.
        after.documents[0].occurrences.push(reference("store/m/foo().", 0));
        after.documents[1].occurrences.push(reference("store/m/foo().", 3));
        crate_symbols(&mut after);
        let mut after_uses = UseLines::new();
        let lines = |l: u32| uses::Skips { lines: vec![(l, l)], spans: vec![] };
        after_uses.insert("src/store.rs".into(), lines(0));
        after_uses.insert("src/store/m.rs".into(), lines(3));
        let p = run(&before(), &after, &none(), &after_uses, &plan()).unwrap();
        assert!(p.is_empty(), "{p:?}");
    }

    #[test]
    fn unplanned_symbol_change_fails() {
        // `bar` disappeared and `baz` appeared: not in the plan.
        let after = built(
            RA,
            vec![
                doc("src/store.rs", vec![def("store/baz().", 12, 10), reference("store/m/foo().", 14)]),
                doc("src/store/m.rs", vec![def("store/m/foo().", 0, 10), def("store/m/", 0, 10)]),
            ],
        );
        let p = run(&before(), &after, &none(), &none(), &plan()).unwrap();
        assert!(p.iter().any(|m| m.contains("bar()")), "{p:?}");
        assert!(p.iter().any(|m| m.contains("new symbol") && m.contains("baz()")), "{p:?}");
    }

    #[test]
    fn a_new_symbol_the_plan_allows_passes() {
        // The same change as above, with both symbols named in `allow_changed`
        // (a function-local item that now has another descriptor).
        let after = built(
            RA,
            vec![
                doc("src/store.rs", vec![def("store/baz().", 12, 10), reference("store/m/foo().", 14)]),
                doc("src/store/m.rs", vec![def("store/m/foo().", 0, 10), def("store/m/", 0, 10)]),
            ],
        );
        let mut allowed = plan();
        allowed.allow_changed = vec!["store/foo().".into(), "store/bar().".into(), "store/baz().".into()];
        let p = run(&before(), &after, &none(), &none(), &allowed).unwrap();
        assert!(p.is_empty(), "{p:?}");
    }

    #[test]
    fn changed_reference_count_fails() {
        let mut after = after_moved();
        after.documents[0].occurrences.push(reference("store/m/foo().", 16));
        crate_symbols(&mut after);
        let p = run(&before(), &after, &none(), &none(), &plan()).unwrap();
        assert_eq!(p.len(), 1, "{p:?}");
        assert!(p[0].contains("1 references before, 2 after"), "{p:?}");
    }

    #[test]
    fn mismatched_analyzer_versions_are_refused() {
        let other = built("2.0.0", before().documents.clone());
        let err = run(&before(), &other, &none(), &none(), &plan()).unwrap_err();
        assert!(err.to_string().contains("different rust-analyzer builds"));
        let other_plan = Plan { rust_analyzer: "9.9.9".into(), ..plan() };
        let err = run(&before(), &before(), &none(), &none(), &other_plan).unwrap_err();
        assert!(err.to_string().contains("plan records"));
    }
}
