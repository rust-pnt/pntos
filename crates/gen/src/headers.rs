//! Reads what bindgen drops from the headers: pointer nullability and each
//! field's brief comment.
//!
//! The headers mark pointers `_Nonnull` or `_Nullable`, mostly via
//! `#pragma clang assume_nonnull`. bindgen drops the marks, and libclang only
//! keeps them in the spelling of a field's full type, so we parse that.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};

/// One pointer level's nullability.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Null {
    Nonnull,
    Nullable,
    /// Unmarked, and not inferred (clang doesn't infer through double
    /// pointers).
    Unspecified,
}

impl Null {
    /// Nullable, or not specified.
    pub fn maybe(self) -> bool {
        self != Null::Nonnull
    }
}

/// A type's nullability, outermost pointer first. Empty if not a pointer.
pub type Levels = Vec<Null>;

/// A function pointer type.
#[derive(Debug, Clone)]
pub struct FnNull {
    pub ret: Levels,
    pub args: Vec<Levels>,
}

/// A struct field.
#[derive(Debug, Clone)]
pub enum FieldNull {
    Data(Levels),
    Fn(FnNull),
}

/// What we know about each `Pntos*` field, by `Struct.field`.
#[derive(Debug, Default)]
pub struct Headers {
    pub fields: HashMap<String, FieldNull>,
    pub briefs: HashMap<String, String>,
}

impl Headers {
    pub fn field(&self, strukt: &str, field: &str) -> Result<&FieldNull> {
        self.fields
            .get(&key(strukt, field))
            .ok_or_else(|| anyhow!("clang reported no field `{strukt}.{field}`"))
    }

    pub fn brief(&self, strukt: &str, field: &str) -> Option<&str> {
        self.briefs.get(&key(strukt, field)).map(String::as_str)
    }
}

/// A field's key, using bindgen's name (which adds `_` to keywords like
/// `type`).
fn key(strukt: &str, field: &str) -> String {
    let c = match field.strip_suffix('_') {
        Some(name) if syn::parse_str::<syn::Ident>(name).is_err() => name,
        _ => field,
    };
    format!("{strukt}.{c}")
}

/// Parse the headers and read every field.
///
/// Runs libclang on its own thread: with `clang-sys`'s `runtime` feature the
/// library is thread-local, and bindgen loads its own on this one.
pub fn read(pntos_headers: &Path, aspn_headers: &Path) -> Result<Headers> {
    let header = pntos_headers.join("pntos.h");
    let mut args = vec![
        "-std=c89".to_owned(),
        format!("-I{}", pntos_headers.display()),
        format!("-I{}", aspn_headers.display()),
        "-include".to_owned(),
        "pntos/extended_messages.h".to_owned(),
    ];
    // libclang can't find its builtin headers on its own, and without
    // `stddef.h` `size_t` becomes `int`.
    let found = clang_sys::support::Clang::find(None, &[])
        .context("no clang installation to take the builtin include paths from")?;
    for dir in found.c_search_paths.unwrap_or_default() {
        args.push(format!("-isystem{}", dir.display()));
    }

    std::thread::spawn(move || parse(&header, &args))
        .join()
        .map_err(|_| anyhow!("the libclang thread panicked"))?
}

fn parse(header: &Path, args: &[String]) -> Result<Headers> {
    let clang = clang::Clang::new().map_err(|e| anyhow!("libclang: {e}"))?;
    let index = clang::Index::new(&clang, false, false);
    let unit = index
        .parser(header)
        .arguments(args)
        .parse()
        .with_context(|| format!("parsing {}", header.display()))?;
    if let Some(d) = unit
        .get_diagnostics()
        .iter()
        .find(|d| d.get_severity() >= clang::diagnostic::Severity::Error)
    {
        bail!("{}: {d}", header.display());
    }

    let mut out = Headers::default();
    for entity in unit.get_entity().get_children() {
        if entity.get_kind() != clang::EntityKind::StructDecl || !entity.is_definition() {
            continue;
        }
        let Some(strukt) = entity.get_name() else {
            continue;
        };
        if !strukt.starts_with("Pntos") {
            continue;
        }
        for field in entity.get_children() {
            if field.get_kind() != clang::EntityKind::FieldDecl {
                continue;
            }
            let name = field.get_name().context("a field with no name")?;
            let ty = field.get_type().context("a field with no type")?;
            // A function pointer typedef keeps its marks in the underlying
            // type.
            let spelling = match ty.get_declaration() {
                Some(decl) if decl.get_kind() == clang::EntityKind::TypedefDecl => decl
                    .get_typedef_underlying_type()
                    .map_or_else(|| ty.get_display_name(), |t| t.get_display_name()),
                _ => ty.get_display_name(),
            };
            let parsed = field_null(&spelling)
                .with_context(|| format!("`{strukt}.{name}`: `{spelling}`"))?;
            out.fields.insert(format!("{strukt}.{name}"), parsed);
            if let Some(brief) = field
                .get_comment_brief()
                .as_deref()
                .and_then(first_sentence)
            {
                out.briefs.insert(format!("{strukt}.{name}"), brief);
            }
        }
    }
    Ok(out)
}

/// A comment's first sentence, on one line.
fn first_sentence(text: &str) -> Option<String> {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let end = text.find(". ").map_or(text.len(), |i| i + 1);
    let sentence = text[..end].trim();
    (!sentence.is_empty()).then(|| sentence.to_owned())
}

/// Parse a type spelling like
/// `PntosMessageArray * _Nullable (* _Nonnull)(struct PntosMediator * _Nonnull, char * _Nullable)`.
fn field_null(spelling: &str) -> Result<FieldNull> {
    let Some(open) = declarator(spelling) else {
        // Inside `PNTOS_ASSUME_NONNULL_BEGIN`, unmarked single pointers are
        // `_Nonnull`, but a data field's spelling doesn't show that.
        let mut levels = levels(spelling);
        if let [only @ Null::Unspecified] = levels.as_mut_slice() {
            *only = Null::Nonnull;
        }
        return Ok(FieldNull::Data(levels));
    };
    let ret = &spelling[..open];
    let rest = &spelling[open + 2..];
    let close = rest.find(')').context("no `)` after `(*`")?;
    let params = rest[close + 1..].trim();
    let params = params
        .strip_prefix('(')
        .and_then(|p| p.strip_suffix(')'))
        .context("no parameter list")?;

    let args = split_top(params)
        .into_iter()
        .filter(|a| *a != "..." && *a != "void")
        .map(|a| match declarator(a) {
            // A callback argument: only its own pointer counts.
            Some(open) => {
                let close = a[open..].find(')').map_or(a.len(), |c| open + c);
                levels(&format!("*{}", &a[open + 2..close]))
            }
            None => levels(a),
        })
        .collect();

    Ok(FieldNull::Fn(FnNull {
        ret: levels(ret),
        args,
    }))
}

/// Where the `(*` of a function pointer declarator starts, at paren depth 0.
fn declarator(spelling: &str) -> Option<usize> {
    let bytes = spelling.as_bytes();
    let mut depth = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'(' if depth == 0 && bytes.get(i + 1) == Some(&b'*') => return Some(i),
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    None
}

/// Split a parameter list on top-level commas.
fn split_top(list: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut start = 0;
    for (i, b) in list.bytes().enumerate() {
        match b {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => {
                out.push(list[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    let last = list[start..].trim();
    if !last.is_empty() {
        out.push(last);
    }
    out
}

/// A plain pointer's levels, outermost first: `char * _Nullable * _Nonnull`
/// is `[Nonnull, Nullable]`.
fn levels(spelling: &str) -> Levels {
    let mut inner_first = Vec::new();
    let mut words = spelling.split_whitespace().peekable();
    while let Some(word) = words.next() {
        for _ in word.matches('*') {
            inner_first.push(Null::Unspecified);
        }
        let mark = match words.peek() {
            Some(&"_Nonnull") => Some(Null::Nonnull),
            Some(&"_Nullable") => Some(Null::Nullable),
            _ => None,
        };
        if let (Some(mark), Some(last)) = (mark, inner_first.last_mut())
            && word.ends_with('*')
        {
            *last = mark;
            words.next();
        }
    }
    inner_first.reverse();
    inner_first
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_read_outermost_first() {
        assert_eq!(levels("int"), vec![]);
        assert_eq!(levels("char * _Nonnull"), vec![Null::Nonnull]);
        assert_eq!(
            levels("char * _Nullable * _Nonnull"),
            vec![Null::Nonnull, Null::Nullable]
        );
        assert_eq!(
            levels("char **"),
            vec![Null::Unspecified, Null::Unspecified]
        );
    }

    #[test]
    fn a_function_pointer_reads_each_part() {
        let FieldNull::Fn(f) = field_null(
            "PntosMessageArray * _Nullable (* _Nonnull)(struct PntosMediator * _Nonnull, \
             AspnTypeTimestamp * _Nonnull, size_t, char * _Nullable)",
        )
        .unwrap() else {
            panic!("a function pointer");
        };
        assert_eq!(f.ret, vec![Null::Nullable]);
        assert_eq!(
            f.args,
            vec![
                vec![Null::Nonnull],
                vec![Null::Nonnull],
                vec![],
                vec![Null::Nullable]
            ]
        );
    }

    #[test]
    fn a_callback_parameter_is_one_level() {
        let FieldNull::Fn(f) = field_null(
            "_Bool (*)(struct PntosRegistry * _Nonnull, void * _Nonnull, \
             void (* _Nullable)(void * _Nonnull, char * _Nonnull))",
        )
        .unwrap() else {
            panic!("a function pointer");
        };
        assert_eq!(f.args[2], vec![Null::Nullable]);
    }
}
