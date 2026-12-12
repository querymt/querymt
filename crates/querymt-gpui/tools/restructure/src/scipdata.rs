//! Helpers over a loaded SCIP index: symbol descriptors, ranges, definitions.
//!
//! rust-analyzer symbols look like `rust-analyzer cargo querymt-gpui 0.0.0
//! store/impl#[AgentsStore]connect().`. Only the descriptor (the part after
//! the package) identifies an item inside the crate.

use scip::types::{Document, Index, Occurrence};

/// `SymbolRole::Definition`.
const ROLE_DEFINITION: i32 = 1;

/// The descriptor part of a symbol, `None` for `local N` symbols.
pub fn descriptor(symbol: &str) -> Option<&str> {
    if symbol.starts_with("local ") {
        return None;
    }
    symbol.splitn(5, ' ').nth(4)
}

/// `true` for a method or free function descriptor.
pub fn is_function(desc: &str) -> bool {
    desc.ends_with("().")
}

/// For a field descriptor (`store/AgentsStore#runtime.`), its owner type name
/// and field name.
pub fn field_of(desc: &str) -> Option<(&str, &str)> {
    let (head, field) = desc.rsplit_once('#')?;
    let field = field.strip_suffix('.')?;
    if field.is_empty() || field.contains(['[', ']', '(', ')', '/', '#']) {
        return None;
    }
    let ty = head.rsplit('/').next()?;
    if ty.is_empty() || ty.contains(['[', ']', '(', ')']) {
        return None;
    }
    Some((ty, field))
}

/// For a method descriptor (`store/impl#[AgentsStore]connect().`), the type
/// the impl block is for and the method name.
pub fn method_of(desc: &str) -> Option<(&str, &str)> {
    let rest = desc.rsplit_once("impl#[")?.1;
    let (ty, name) = rest.split_once(']')?;
    let name = name.strip_suffix("().")?;
    // `impl#[T]` may carry generics or a trait: `[T][Trait]name().`.
    let ty = ty.rsplit('/').next().unwrap_or(ty);
    Some((ty, name))
}

/// A zero-based source position range, line and character.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Span {
    pub start: (i32, i32),
    pub end: (i32, i32),
}

impl Span {
    pub fn from_range(range: &[i32]) -> Option<Span> {
        match range {
            [l, s, e] => Some(Span { start: (*l, *s), end: (*l, *e) }),
            [sl, sc, el, ec] => Some(Span { start: (*sl, *sc), end: (*el, *ec) }),
            _ => None,
        }
    }

    /// Number of source lines the span covers.
    pub fn lines(&self) -> usize {
        usize::try_from(self.end.0 - self.start.0).unwrap_or(0) + 1
    }

    pub fn contains(&self, other: &Span) -> bool {
        self.start <= other.start && other.end <= self.end
    }
}

pub fn is_definition(occ: &Occurrence) -> bool {
    occ.symbol_roles & ROLE_DEFINITION != 0
}

pub fn span(occ: &Occurrence) -> Option<Span> {
    Span::from_range(&occ.range)
}

/// Full extent of a definition: `enclosing_range` when the indexer provides
/// it, else the name range only.
pub fn enclosing(occ: &Occurrence) -> Option<Span> {
    Span::from_range(&occ.enclosing_range).or_else(|| span(occ))
}

/// One function definition of the index.
#[derive(Clone, Debug)]
pub struct FnDef {
    pub desc: String,
    pub path: String,
    pub span: Span,
}

/// All function definitions with their extents, in document order.
pub fn function_defs(index: &Index) -> Vec<FnDef> {
    let mut out = Vec::new();
    for doc in &index.documents {
        for occ in &doc.occurrences {
            if !is_definition(occ) {
                continue;
            }
            let Some(desc) = descriptor(&occ.symbol) else { continue };
            if !is_function(desc) {
                continue;
            }
            if let Some(span) = enclosing(occ) {
                out.push(FnDef {
                    desc: desc.to_string(),
                    path: doc.relative_path.clone(),
                    span,
                });
            }
        }
    }
    out
}

/// The innermost function definition of `doc` that contains `at`.
pub fn innermost<'a>(defs: &'a [(&'a str, Span)], at: &Span) -> Option<&'a str> {
    defs.iter()
        .filter(|(_, s)| s.contains(at))
        .min_by_key(|(_, s)| s.lines())
        .map(|(d, _)| *d)
}

/// Function extents of one document, for `innermost`.
pub fn doc_function_spans(doc: &Document) -> Vec<(&str, Span)> {
    let mut out = Vec::new();
    for occ in &doc.occurrences {
        if !is_definition(occ) {
            continue;
        }
        let Some(desc) = descriptor(&occ.symbol) else { continue };
        if is_function(desc) {
            if let Some(span) = enclosing(occ) {
                out.push((desc, span));
            }
        }
    }
    out
}

#[cfg(test)]
pub mod fixture {
    //! A small builder for fixture indexes used by the tool's own tests.

    use scip::types::{Document, Index, Metadata, Occurrence, ToolInfo};

    pub fn sym(desc: &str) -> String {
        format!("rust-analyzer cargo fixture 0.0.0 {desc}")
    }

    pub fn index(version: &str, documents: Vec<Document>) -> Index {
        let mut tool = ToolInfo::new();
        tool.name = "rust-analyzer".into();
        tool.version = version.into();
        let mut meta = Metadata::new();
        meta.tool_info = Some(tool).into();
        let mut index = Index::new();
        index.metadata = Some(meta).into();
        index.documents = documents;
        index
    }

    pub fn doc(path: &str, occurrences: Vec<Occurrence>) -> Document {
        let mut d = Document::new();
        d.relative_path = path.into();
        d.occurrences = occurrences;
        d
    }

    /// A definition with an enclosing range of `lines` lines starting at `line`.
    pub fn def(desc: &str, line: i32, lines: i32) -> Occurrence {
        let mut o = Occurrence::new();
        o.symbol = sym(desc);
        o.symbol_roles = 1;
        o.range = vec![line, 4, 10];
        o.enclosing_range = vec![line, 0, line + lines - 1, 1];
        o
    }

    /// A reference at `line`.
    pub fn reference(desc: &str, line: i32) -> Occurrence {
        let mut o = Occurrence::new();
        o.symbol = sym(desc);
        o.range = vec![line, 8, 14];
        o
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptors_skip_the_package() {
        assert_eq!(
            descriptor("rust-analyzer cargo querymt-gpui 0.0.0 store/impl#[AgentsStore]connect()."),
            Some("store/impl#[AgentsStore]connect().")
        );
        assert_eq!(descriptor("local 12"), None);
    }

    #[test]
    fn fields_and_methods_are_told_apart() {
        assert_eq!(field_of("store/AgentsStore#runtime."), Some(("AgentsStore", "runtime")));
        assert_eq!(field_of("store/impl#[AgentsStore]connect()."), None);
        assert_eq!(
            method_of("store/impl#[AgentsStore]connect()."),
            Some(("AgentsStore", "connect"))
        );
        assert_eq!(method_of("store/connect()."), None);
    }
}
