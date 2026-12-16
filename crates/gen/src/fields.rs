//! Replaces the pointer fields in bindgen's output with `pntos_abi::layout`
//! types.
//!
//! | C field | Rust type |
//! |---|---|
//! | `PntosManagedMemory* memory`, first | `Memory` |
//! | an array, in [`Arrays`] | `Array<T, E>` |
//! | `char*` | `Str` |
//! | `T*` to a single value | `Ref<T>` |
//! | a count read by an extent | `Shape<N>` |
//!
//! Arrays of `char*` have `Str` elements, and arrays of `T*` have `Ref<T>`.
//!
//! The headers don't specify array lengths. The ICD has them for `Aspn23*`
//! structs, and [`PNTOS_ARRAYS`] has the rest, taken from the header comments.
//! A pointer to a number or a pointer with no known extent is an error.
//!
//! Structs containing a typed field, at any depth, lose `Copy` and `Clone`.
//! Every struct gets a `Default` with null pointers and zero counts.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, bail};
use aspn_icd::Icd;
use aspn_icd::model::{Dim, FieldKind};
use proc_macro2::Span;
use syn::parse_quote;

use crate::aspn_conv::{c_field, c_name};
use crate::types::{is_c_string, path_ident, pointee};

/// How long an array field is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Extent {
    /// A count field.
    Of(String),
    /// A count field, squared.
    Square(String),
    /// Two count fields, multiplied.
    Product(String, String),
    /// A hand-written `Extent` in `pntos-abi`, and the count fields it reads.
    Named {
        path: &'static str,
        shapes: &'static [&'static str],
    },
}

impl Extent {
    fn shapes(&self) -> Vec<&str> {
        match self {
            Self::Of(a) | Self::Square(a) => vec![a],
            Self::Product(a, b) => vec![a, b],
            Self::Named { shapes, .. } => shapes.to_vec(),
        }
    }

    fn tokens(&self, strukt: &syn::Ident) -> syn::Type {
        let frt = |f: &str| -> syn::Type {
            let f = syn::Ident::new(f, Span::call_site());
            parse_quote!(crate::field_of!(#strukt, #f))
        };
        match self {
            Self::Of(a) => {
                let a = frt(a);
                parse_quote!(crate::layout::Of<#a>)
            }
            Self::Square(a) => {
                let a = frt(a);
                parse_quote!(crate::layout::Square<#a>)
            }
            Self::Product(a, b) => {
                let (a, b) = (frt(a), frt(b));
                parse_quote!(crate::layout::Product<#a, #b>)
            }
            Self::Named { path, .. } => syn::parse_str(path).expect("a path in `PNTOS_ARRAYS`"),
        }
    }
}

/// Array extents for the structs that aren't in the ICD.
const PNTOS_ARRAYS: &[(&str, &str, PntosExtent)] = &[
    (
        "AspnExtendedSerializedMessage",
        "data",
        PntosExtent::Of("data_len"),
    ),
    ("PntosByteArray", "data", PntosExtent::Of("num_bytes")),
    (
        "PntosCrossCovariances",
        "block_labels",
        PntosExtent::Of("num_covariances"),
    ),
    (
        "PntosCrossCovariances",
        "cross_covariances",
        PntosExtent::Of("num_covariances"),
    ),
    ("PntosDoubleArray", "data", PntosExtent::Of("num_doubles")),
    (
        "PntosEstimateWithCovariance",
        "covariance",
        PntosExtent::Named("crate::containers::CovarianceExtent", &["type_", "length"]),
    ),
    (
        "PntosEstimateWithCovariance",
        "estimate",
        PntosExtent::Named("crate::containers::EstimateExtent", &["type_", "length"]),
    ),
    ("PntosIntArray", "data", PntosExtent::Of("num_ints")),
    ("PntosMatrix", "data", PntosExtent::Product("rows", "cols")),
    ("PntosMessageArray", "data", PntosExtent::Of("num_messages")),
    (
        "PntosMessageTypeArray",
        "data",
        PntosExtent::Of("num_types"),
    ),
    (
        "PntosPluginArray",
        "plugins",
        PntosExtent::Of("num_plugins"),
    ),
    (
        "PntosPreprocessorPlugin",
        "preprocessor_identifiers",
        PntosExtent::Of("num_preprocessors"),
    ),
    (
        "PntosStandardMeasurementProcessor",
        "state_block_labels",
        PntosExtent::Of("num_state_block_labels"),
    ),
    (
        "PntosStandardStateModelProvider",
        "block_identifiers",
        PntosExtent::Of("num_blocks"),
    ),
    (
        "PntosStandardStateModelProvider",
        "processor_identifiers",
        PntosExtent::Of("num_processors"),
    ),
    (
        "PntosStandardStateModelProvider",
        "virtual_block_identifiers",
        PntosExtent::Of("num_virtual_blocks"),
    ),
    ("PntosStringArray", "data", PntosExtent::Of("num_strings")),
];

/// An [`Extent`] usable in a `const`.
enum PntosExtent {
    Of(&'static str),
    Product(&'static str, &'static str),
    Named(&'static str, &'static [&'static str]),
}

/// Every array field's extent, by struct and field.
#[derive(Debug, Default)]
pub struct Arrays(BTreeMap<(String, String), Extent>);

impl Arrays {
    /// From [`PNTOS_ARRAYS`] and the ICD.
    pub fn new(icd: &Icd) -> Result<Self> {
        let mut out = Self::default();
        for (strukt, field, extent) in PNTOS_ARRAYS {
            let extent = match extent {
                PntosExtent::Of(a) => Extent::Of((*a).to_owned()),
                PntosExtent::Product(a, b) => Extent::Product((*a).to_owned(), (*b).to_owned()),
                PntosExtent::Named(path, shapes) => Extent::Named { path, shapes },
            };
            out.insert(strukt, field, extent)?;
        }
        for def in icd.defs() {
            let strukt = c_name(&def.name);
            for field in &def.fields {
                let FieldKind::Typed(ty) = &field.kind else {
                    continue;
                };
                let extent = match ty.dims.as_slice() {
                    [Dim::Field(a)] => Extent::Of(c_field(a)),
                    [Dim::Field(a), Dim::Field(b)] if a == b => Extent::Square(c_field(a)),
                    [Dim::Field(a), Dim::Field(b)] => Extent::Product(c_field(a), c_field(b)),
                    [] | [Dim::Fixed(_)] | [Dim::Fixed(_), Dim::Fixed(_)] => continue,
                    other => bail!(
                        "`{}.{}` has dimensions {other:?}, which have no extent here",
                        def.name,
                        field.name
                    ),
                };
                out.insert(&strukt, &c_field(&field.name), extent)?;
            }
        }
        Ok(out)
    }

    fn insert(&mut self, strukt: &str, field: &str, extent: Extent) -> Result<()> {
        let key = (strukt.to_owned(), field.to_owned());
        if self.0.insert(key, extent).is_some() {
            bail!("`{strukt}.{field}` has two extents");
        }
        Ok(())
    }

    fn get(&self, strukt: &str, field: &str) -> Option<&Extent> {
        self.0.get(&(strukt.to_owned(), field.to_owned()))
    }

    /// One struct's extents.
    fn of<'a>(&'a self, strukt: &'a str) -> impl Iterator<Item = (&'a str, &'a Extent)> + 'a {
        self.0
            .iter()
            .filter(move |((s, _), _)| s == strukt)
            .map(|((_, f), e)| (f.as_str(), e))
    }
}

/// Retype the pointer fields in `file`.
pub fn retype_file(file: &mut syn::File, arrays: &Arrays) -> Result<()> {
    let names: BTreeSet<String> = file
        .items
        .iter()
        .filter_map(|item| match item {
            syn::Item::Struct(s) => Some(s.ident.to_string()),
            _ => None,
        })
        .collect();
    for (strukt, field) in arrays.0.keys() {
        if !names.contains(strukt) {
            bail!("`{strukt}.{field}` has an extent, and bindgen wrote no `{strukt}`");
        }
    }

    let mut typed = BTreeSet::new();
    for item in &mut file.items {
        if let syn::Item::Struct(s) = item
            && covered(&s.ident)
            && retype_struct(s, arrays)?
        {
            typed.insert(s.ident.clone());
        }
    }

    // Propagate to structs containing typed structs. A struct can't contain
    // itself, so this terminates.
    loop {
        let grown: Vec<syn::Ident> = file
            .items
            .iter()
            .filter_map(|item| match item {
                syn::Item::Struct(s)
                    if covered(&s.ident)
                        && !typed.contains(&s.ident)
                        && s.fields.iter().any(|f| contains(&f.ty, &typed)) =>
                {
                    Some(s.ident.clone())
                }
                _ => None,
            })
            .collect();
        if grown.is_empty() {
            break;
        }
        typed.extend(grown);
    }

    for item in &mut file.items {
        if let syn::Item::Struct(s) = item
            && covered(&s.ident)
        {
            derive(s, typed.contains(&s.ident));
        }
    }
    let starts = starts(file);
    file.items.extend(starts);
    let markers = markers(file);
    file.items.push(markers);
    Ok(())
}

/// The `fields!` call declaring a `Field` type for every field, for
/// `field_of!`.
fn markers(file: &syn::File) -> syn::Item {
    let structs = file.items.iter().filter_map(|item| match item {
        syn::Item::Struct(s) => {
            let syn::Fields::Named(named) = &s.fields else {
                return None;
            };
            let (vis, name) = (&s.vis, &s.ident);
            let fields = named.named.iter().map(|f| {
                let (field, ty) = (&f.ident, &f.ty);
                quote::quote!(#field: #ty)
            });
            Some(quote::quote!(#vis #name { #(#fields),* }))
        }
        _ => None,
    });
    parse_quote!(crate::layout::fields! { #(#structs)* })
}

/// `Starts<T>` impls for each struct and everything it starts with: its first
/// field, that field's first field, and so on.
fn starts(file: &syn::File) -> Vec<syn::Item> {
    let memory: syn::Type = parse_quote!(crate::layout::Memory);
    // Each struct's first field.
    let first: BTreeMap<syn::Ident, (syn::Ident, syn::Type)> = file
        .items
        .iter()
        .filter_map(|item| match item {
            syn::Item::Struct(s) if covered(&s.ident) => {
                let f = s.fields.iter().next()?;
                Some((s.ident.clone(), (f.ident.clone()?, f.ty.clone())))
            }
            _ => None,
        })
        .collect();
    // Typedefs like `typedef Aspn23TypeHeader AspnBase;`.
    let aliases: BTreeMap<syn::Ident, syn::Ident> = file
        .items
        .iter()
        .filter_map(|item| match item {
            syn::Item::Type(t) => Some((t.ident.clone(), path_ident(&t.ty)?.clone())),
            _ => None,
        })
        .collect();
    // The struct a field type refers to, if it's in `first`.
    let resolve = |ty: &syn::Type| -> Option<&syn::Ident> {
        let name = path_ident(ty)?;
        let name = aliases.get(name).unwrap_or(name);
        first.get_key_value(name).map(|(k, _)| k)
    };

    let mut out = Vec::new();
    for strukt in first.keys() {
        let mut at = strukt;
        let mut path: Option<syn::Type> = None;
        // A struct can't contain itself, so this terminates.
        while let Some((field, ty)) = first.get(at) {
            let step: syn::Type = parse_quote!(crate::field_of!(#at, #field));
            path = Some(match path {
                None => step,
                Some(p) => parse_quote!(crate::layout::Then<#p, #step>),
            });
            let next = match resolve(ty) {
                Some(next) => Some(next),
                None if *ty == memory => None,
                None => break,
            };
            out.push(parse_quote! {
                impl crate::layout::Starts<#ty> for #strukt {
                    type Path = #path;
                }
            });
            match next {
                Some(next) => at = next,
                None => break,
            }
        }
    }
    out
}

/// The pntOS and ASPN structs.
fn covered(name: &syn::Ident) -> bool {
    let name = name.to_string();
    name.starts_with("Pntos") || name.starts_with("Aspn")
}

/// Whether `ty` is one of `structs`, or an array of one.
fn contains(ty: &syn::Type, structs: &BTreeSet<syn::Ident>) -> bool {
    match ty {
        syn::Type::Array(a) => contains(&a.elem, structs),
        _ => path_ident(ty).is_some_and(|i| structs.contains(i)),
    }
}

/// Retype one struct's fields. Returns whether any field is typed.
fn retype_struct(s: &mut syn::ItemStruct, arrays: &Arrays) -> Result<bool> {
    let name = s.ident.to_string();
    let field_names: BTreeSet<String> = s
        .fields
        .iter()
        .filter_map(|f| f.ident.as_ref().map(ToString::to_string))
        .collect();
    let mut shapes = BTreeSet::new();
    for (field, extent) in arrays.of(&name) {
        if !field_names.contains(field) {
            bail!("`{name}.{field}` has an extent, and `{name}` has no such field");
        }
        for shape in extent.shapes() {
            if !field_names.contains(shape) {
                bail!(
                    "the extent of `{name}.{field}` reads `{shape}`, and `{name}` has no such field"
                );
            }
            shapes.insert(shape.to_owned());
        }
    }

    let memory: syn::Type = parse_quote!(*mut PntosManagedMemory);
    let mut any = false;
    for (i, f) in s.fields.iter_mut().enumerate() {
        let Some(field) = f.ident.as_ref().map(ToString::to_string) else {
            bail!("`{name}` has an unnamed field");
        };
        let new: Option<syn::Type> = if i == 0 && field == "memory" && f.ty == memory {
            Some(parse_quote!(crate::layout::Memory))
        } else if let Some(extent) = arrays.get(&name, &field) {
            let Some(elem) = pointee(&f.ty) else {
                bail!("`{name}.{field}` has an extent and is not a pointer");
            };
            let elem = element(elem);
            let extent = extent.tokens(&s.ident);
            Some(parse_quote!(crate::layout::Array<#elem, #extent>))
        } else if shapes.contains(&field) {
            let n = &f.ty;
            Some(parse_quote!(crate::layout::Shape<#n>))
        } else if is_c_string(&f.ty) {
            Some(parse_quote!(crate::layout::Str))
        } else if let syn::Type::Ptr(p) = &f.ty {
            let elem = &*p.elem;
            if p.mutability.is_none() || pointee(elem).is_some() || !is_struct(elem) {
                bail!(
                    "`{name}.{field}` is a pointer with no extent; give it one in `PNTOS_ARRAYS` or the ICD"
                );
            }
            Some(parse_quote!(crate::layout::Ref<#elem>))
        } else {
            None
        };
        if let Some(new) = new {
            f.ty = new;
            any = true;
        }
    }
    Ok(any)
}

/// An array's element type: `Str` for `char*`, `Ref<T>` for `T*`, otherwise
/// `T`.
fn element(elem: &syn::Type) -> syn::Type {
    if is_c_string(elem) {
        parse_quote!(crate::layout::Str)
    } else if let Some(t) = pointee(elem) {
        parse_quote!(crate::layout::Ref<#t>)
    } else {
        elem.clone()
    }
}

/// Whether the type is one of the named structs.
fn is_struct(ty: &syn::Type) -> bool {
    path_ident(ty).is_some_and(covered)
}

/// Derive `Default` on every struct, and `Copy` and `Clone` on those without
/// typed fields.
fn derive(s: &mut syn::ItemStruct, typed: bool) {
    let mut derives: Vec<syn::Path> = Vec::new();
    s.attrs.retain(|a| {
        if !a.path().is_ident("derive") {
            return true;
        }
        let _ = a.parse_nested_meta(|m| {
            derives.push(m.path);
            Ok(())
        });
        false
    });
    if typed {
        derives.retain(|p| !p.is_ident("Copy") && !p.is_ident("Clone"));
    }
    derives.push(parse_quote!(Default));
    s.attrs.push(parse_quote!(#[derive(#(#derives),*)]));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::argument_of;

    fn arrays(entries: &[(&str, &str, Extent)]) -> Arrays {
        let mut out = Arrays::default();
        for (s, f, e) in entries {
            out.insert(s, f, e.clone()).expect("distinct entries");
        }
        out
    }

    fn field<'a>(s: &'a syn::ItemStruct, name: &str) -> &'a syn::Type {
        &s.fields
            .iter()
            .find(|f| f.ident.as_ref().is_some_and(|i| i == name))
            .expect("the field is in the struct")
            .ty
    }

    #[test]
    fn an_array_and_its_count_get_typed_fields() {
        let mut s: syn::ItemStruct = parse_quote! {
            #[derive(Debug, Copy, Clone)]
            pub struct PntosDoubleArray {
                pub memory: *mut PntosManagedMemory,
                pub data: *mut f64,
                pub num_doubles: usize,
            }
        };
        let arrays = arrays(&[("PntosDoubleArray", "data", Extent::Of("num_doubles".into()))]);
        assert!(retype_struct(&mut s, &arrays).expect("a known struct"));
        derive(&mut s, true);
        let memory: syn::Type = parse_quote!(crate::layout::Memory);
        let data: syn::Type = parse_quote!(crate::layout::Array<
            f64,
            crate::layout::Of<crate::field_of!(PntosDoubleArray, num_doubles)>
        >);
        let count: syn::Type = parse_quote!(crate::layout::Shape<usize>);
        assert_eq!(field(&s, "memory"), &memory);
        assert_eq!(field(&s, "data"), &data);
        assert_eq!(field(&s, "num_doubles"), &count);
        let derives: syn::Attribute = parse_quote!(#[derive(Debug, Default)]);
        assert_eq!(s.attrs, vec![derives]);
    }

    #[test]
    fn pointer_arrays_get_typed_elements() {
        let mut s: syn::ItemStruct = parse_quote! {
            pub struct PntosCrossCovariances {
                pub memory: *mut PntosManagedMemory,
                pub num_covariances: usize,
                pub block_labels: *mut *mut ::core::ffi::c_char,
                pub cross_covariances: *mut *mut PntosMatrix,
            }
        };
        let of = Extent::Of("num_covariances".into());
        let arrays = arrays(&[
            ("PntosCrossCovariances", "block_labels", of.clone()),
            ("PntosCrossCovariances", "cross_covariances", of),
        ]);
        retype_struct(&mut s, &arrays).expect("a known struct");
        let elem = |f| argument_of(field(&s, f), "Array").expect("an `Array` field");
        let labels: syn::Type = parse_quote!(crate::layout::Str);
        let matrices: syn::Type = parse_quote!(crate::layout::Ref<PntosMatrix>);
        assert_eq!(elem("block_labels"), &labels);
        assert_eq!(elem("cross_covariances"), &matrices);
    }

    #[test]
    fn a_number_pointer_with_no_extent_fails() {
        let mut s: syn::ItemStruct = parse_quote! {
            pub struct PntosIntArray {
                pub memory: *mut PntosManagedMemory,
                pub data: *mut i64,
                pub num_ints: usize,
            }
        };
        assert!(retype_struct(&mut s, &Arrays::default()).is_err());
    }

    #[test]
    fn an_extent_on_a_missing_count_fails() {
        let mut s: syn::ItemStruct = parse_quote! {
            pub struct PntosIntArray {
                pub data: *mut i64,
            }
        };
        let arrays = arrays(&[("PntosIntArray", "data", Extent::Of("num_ints".into()))]);
        assert!(retype_struct(&mut s, &arrays).is_err());
    }

    #[test]
    fn a_struct_starts_with_each_first_field_down_to_memory() {
        let file: syn::File = parse_quote! {
            pub struct PntosCommonPlugin {
                pub memory: crate::layout::Memory,
                pub plugin_type: u32,
            }
            pub struct PntosTransportPlugin {
                pub common: PntosCommonPlugin,
            }
        };
        let impls: Vec<syn::Item> = starts(&file);
        let expected: Vec<syn::Item> = vec![
            parse_quote! {
                impl crate::layout::Starts<crate::layout::Memory> for PntosCommonPlugin {
                    type Path = crate::field_of!(PntosCommonPlugin, memory);
                }
            },
            parse_quote! {
                impl crate::layout::Starts<PntosCommonPlugin> for PntosTransportPlugin {
                    type Path = crate::field_of!(PntosTransportPlugin, common);
                }
            },
            parse_quote! {
                impl crate::layout::Starts<crate::layout::Memory> for PntosTransportPlugin {
                    type Path = crate::layout::Then<
                        crate::field_of!(PntosTransportPlugin, common),
                        crate::field_of!(PntosCommonPlugin, memory)
                    >;
                }
            },
        ];
        assert_eq!(impls, expected);
    }

    #[test]
    fn each_field_of_each_struct_gets_a_marker() {
        let file: syn::File = parse_quote! {
            pub struct PntosDoubleArray {
                pub memory: crate::layout::Memory,
                pub num_doubles: crate::layout::Shape<usize>,
            }
            pub union Bits {
                pub word: u32,
            }
        };
        let expected: syn::Item = parse_quote! {
            crate::layout::fields! {
                pub PntosDoubleArray {
                    memory: crate::layout::Memory,
                    num_doubles: crate::layout::Shape<usize>
                }
            }
        };
        assert_eq!(markers(&file), expected);
    }

    #[test]
    fn a_single_struct_pointer_is_a_ref() {
        let mut s: syn::ItemStruct = parse_quote! {
            pub struct PntosMediator {
                pub memory: *mut PntosManagedMemory,
                pub registry: *mut PntosRegistry,
                pub name: *mut ::core::ffi::c_char,
            }
        };
        retype_struct(&mut s, &Arrays::default()).expect("no arrays");
        let registry: syn::Type = parse_quote!(crate::layout::Ref<PntosRegistry>);
        let name: syn::Type = parse_quote!(crate::layout::Str);
        assert_eq!(field(&s, "registry"), &registry);
        assert_eq!(field(&s, "name"), &name);
    }
}
