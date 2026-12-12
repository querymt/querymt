//! `report`: the analysis behind the proposal, made reproducible.
//!
//! * methods per type (`AgentsStore` has 365),
//! * field reads from outside the store, per type (43 `AgentRuntime` fields),
//! * functions over N lines (22 over 250),
//! * field-touch sets per function (the clusters the move plans start from),
//! * production vs test lines per file.
//!
//! SCIP from rust-analyzer carries no read/write role, so "reads" counts every
//! non-definition reference to a field, writes included.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use scip::types::Index;

use crate::scipdata::{
    self, FnDef, descriptor, doc_function_spans, field_of, innermost, is_definition, method_of,
    span,
};
use crate::srcmetrics::FileLines;

/// Types whose fields define the clusters (design D5).
pub const CLUSTER_TYPES: [&str; 8] = [
    "AgentsStore",
    "AgentRuntime",
    "Prefs",
    "Connection",
    "Catalog",
    "ModelsState",
    "MeshState",
    "AuthState",
];

/// Anything under these paths is "the store" for external-read purposes.
pub const STORE_PREFIX: &str = "src/store";

/// Distinct methods defined in `impl` blocks for type `ty`.
pub fn method_count(index: &Index, ty: &str) -> usize {
    let mut set = BTreeSet::new();
    for doc in &index.documents {
        for occ in &doc.occurrences {
            if !is_definition(occ) {
                continue;
            }
            if let Some(desc) = descriptor(&occ.symbol) {
                if method_of(desc).is_some_and(|(t, _)| t == ty) {
                    set.insert(desc.to_string());
                }
            }
        }
    }
    set.len()
}

/// Fields of `ty` referenced from files outside the store, with counts.
pub fn external_reads(index: &Index, ty: &str) -> BTreeMap<String, usize> {
    let mut out = BTreeMap::new();
    for doc in &index.documents {
        if doc.relative_path.starts_with(STORE_PREFIX) {
            continue;
        }
        for occ in &doc.occurrences {
            if is_definition(occ) {
                continue;
            }
            let Some(desc) = descriptor(&occ.symbol) else { continue };
            if let Some((t, field)) = field_of(desc) {
                if t == ty {
                    *out.entry(field.to_string()).or_insert(0) += 1;
                }
            }
        }
    }
    out
}

/// `external_reads` over several indexes (host and wasm): code under a `cfg`
/// is only visible to the index that enables it.
pub fn external_reads_all(indexes: &[&Index], ty: &str) -> BTreeMap<String, usize> {
    let mut out = BTreeMap::new();
    for index in indexes {
        for (field, n) in external_reads(index, ty) {
            let slot = out.entry(field).or_insert(0);
            *slot = (*slot).max(n);
        }
    }
    out
}

/// Fields of `ty` defined in the index.
pub fn defined_fields(index: &Index, ty: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for doc in &index.documents {
        for occ in &doc.occurrences {
            if !is_definition(occ) {
                continue;
            }
            if let Some(desc) = descriptor(&occ.symbol) {
                if let Some((t, f)) = field_of(desc) {
                    if t == ty {
                        out.insert(f.to_string());
                    }
                }
            }
        }
    }
    out
}

/// Functions with more than `limit` lines between their enclosing range.
pub fn long_functions(index: &Index, limit: usize) -> Vec<FnDef> {
    let mut out: Vec<FnDef> = scipdata::function_defs(index)
        .into_iter()
        .filter(|f| f.span.lines() > limit)
        .collect();
    out.sort_by_key(|f| std::cmp::Reverse(f.span.lines()));
    out
}

/// A field of one of the cluster types.
pub type FieldRef = (String, String);

/// The fields each function touches (`(type, field)` pairs of the cluster
/// types), for the functions defined in documents under `path_prefix`.
pub fn function_touches(index: &Index, path_prefix: &str) -> Vec<(FnDef, BTreeSet<FieldRef>)> {
    let mut out = Vec::new();
    for doc in &index.documents {
        if !doc.relative_path.starts_with(path_prefix) {
            continue;
        }
        let spans = doc_function_spans(doc);
        let mut touches: BTreeMap<&str, BTreeSet<FieldRef>> = BTreeMap::new();
        for occ in &doc.occurrences {
            if is_definition(occ) {
                continue;
            }
            let Some(desc) = descriptor(&occ.symbol) else { continue };
            let Some((ty, field)) = field_of(desc) else { continue };
            if !CLUSTER_TYPES.contains(&ty) {
                continue;
            }
            let Some(at) = span(occ) else { continue };
            if let Some(owner) = innermost(&spans, &at) {
                touches
                    .entry(owner)
                    .or_default()
                    .insert((ty.to_string(), field.to_string()));
            }
        }
        for occ in &doc.occurrences {
            if !is_definition(occ) {
                continue;
            }
            let Some(desc) = descriptor(&occ.symbol) else { continue };
            if !scipdata::is_function(desc) {
                continue;
            }
            let Some(sp) = scipdata::enclosing(occ) else { continue };
            out.push((
                FnDef { desc: desc.to_string(), path: doc.relative_path.clone(), span: sp },
                touches.get(desc).cloned().unwrap_or_default(),
            ));
        }
    }
    out
}

/// The headline numbers of the report, separated from printing so tests can
/// assert on them.
#[derive(Debug, Default)]
pub struct Summary {
    pub methods: BTreeMap<String, usize>,
    pub external_fields: BTreeMap<String, usize>,
    pub total_fields: BTreeMap<String, usize>,
    pub long_functions: usize,
}

pub fn summarize(index: &Index, extra: &[&Index], long_limit: usize) -> Summary {
    let mut s = Summary::default();
    for ty in CLUSTER_TYPES.iter().chain(&["QmtApp", "SessionPane"]) {
        s.methods.insert((*ty).to_string(), method_count(index, ty));
    }
    for ty in CLUSTER_TYPES {
        let mut all = vec![index];
        all.extend_from_slice(extra);
        s.external_fields.insert(ty.to_string(), external_reads_all(&all, ty).len());
        s.total_fields.insert(ty.to_string(), defined_fields(index, ty).len());
    }
    s.long_functions = long_functions(index, long_limit).len();
    s
}

pub fn render(
    index: &Index,
    extra: &[&Index],
    files: &[FileLines],
    long_limit: usize,
    touches_prefix: &str,
    top_files: usize,
) -> String {
    let mut out = String::new();
    let summary = summarize(index, extra, long_limit);
    let mut all = vec![index];
    all.extend_from_slice(extra);
    let _ = writeln!(out, "== methods per type");
    for (ty, n) in &summary.methods {
        let _ = writeln!(out, "{ty}: {n}");
    }
    let _ = writeln!(out, "\n== fields read outside {STORE_PREFIX}* (references, writes included)");
    for ty in CLUSTER_TYPES {
        let reads = external_reads_all(&all, ty);
        let _ = writeln!(
            out,
            "{ty}: {} of {} fields",
            summary.external_fields[ty], summary.total_fields[ty]
        );
        let mut sorted: Vec<_> = reads.iter().collect();
        sorted.sort_by_key(|(_, n)| std::cmp::Reverse(**n));
        for (field, n) in sorted {
            let _ = writeln!(out, "  {field}: {n}");
        }
    }
    let _ = writeln!(out, "\n== functions over {long_limit} lines (SCIP enclosing range)");
    let _ = writeln!(out, "count: {}", summary.long_functions);
    for f in long_functions(index, long_limit) {
        let _ = writeln!(out, "  {:>5}  {}  {}", f.span.lines(), f.path, f.desc);
    }
    let _ = writeln!(out, "\n== field touches per function in {touches_prefix}*");
    for (f, touched) in function_touches(index, touches_prefix) {
        if touched.is_empty() {
            continue;
        }
        let fields: Vec<String> = touched.iter().map(|(t, f)| format!("{t}.{f}")).collect();
        let _ = writeln!(out, "  {} [{} lines]: {}", f.desc, f.span.lines(), fields.join(", "));
    }
    let _ = writeln!(out, "\n== production vs test lines (largest {top_files} files)");
    let mut sorted: Vec<&FileLines> = files.iter().collect();
    sorted.sort_by_key(|f| std::cmp::Reverse(f.production + f.test));
    for f in sorted.into_iter().take(top_files) {
        let _ = writeln!(out, "  {:>6} prod {:>6} test  src/{}", f.production, f.test, f.path);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scipdata::fixture::{def, doc, index, reference};

    fn fixture() -> Index {
        index(
            "1.0.0",
            vec![
                doc(
                    "src/store.rs",
                    vec![
                        def("store/AgentRuntime#", 1, 3),
                        def("store/AgentRuntime#sessions.", 2, 1),
                        def("store/AgentRuntime#models.", 3, 1),
                        def("store/impl#[AgentsStore]connect().", 10, 300),
                        reference("store/AgentRuntime#sessions.", 12),
                        def("store/impl#[AgentsStore]disconnect().", 320, 10),
                        reference("store/AgentRuntime#sessions.", 322),
                        reference("store/AgentRuntime#models.", 323),
                    ],
                ),
                doc(
                    "src/ui/list.rs",
                    vec![
                        def("ui/impl#[QmtApp]render().", 1, 5),
                        reference("store/AgentRuntime#sessions.", 2),
                    ],
                ),
            ],
        )
    }

    #[test]
    fn counts_methods_per_type() {
        let idx = fixture();
        assert_eq!(method_count(&idx, "AgentsStore"), 2);
        assert_eq!(method_count(&idx, "QmtApp"), 1);
    }

    #[test]
    fn external_reads_ignore_the_store_itself() {
        let reads = external_reads(&fixture(), "AgentRuntime");
        assert_eq!(reads.len(), 1);
        assert_eq!(reads["sessions"], 1);
    }

    #[test]
    fn long_functions_use_the_enclosing_range() {
        let long = long_functions(&fixture(), 250);
        assert_eq!(long.len(), 1);
        assert!(long[0].desc.ends_with("connect()."));
    }

    #[test]
    fn touches_are_attributed_to_the_innermost_function() {
        let touches = function_touches(&fixture(), "src/store");
        let disconnect = touches.iter().find(|(f, _)| f.desc.contains("disconnect")).unwrap();
        assert_eq!(disconnect.1.len(), 2);
        let connect = touches.iter().find(|(f, _)| f.desc.contains("connect()") && !f.desc.contains("dis")).unwrap();
        assert_eq!(connect.1.len(), 1);
    }

    #[test]
    fn summary_reports_field_totals() {
        let s = summarize(&fixture(), &[], 250);
        assert_eq!(s.total_fields["AgentRuntime"], 2);
        assert_eq!(s.external_fields["AgentRuntime"], 1);
        assert_eq!(s.long_functions, 1);
    }
}
