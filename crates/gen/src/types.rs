//! Matching on the shapes of types in bindgen's output.

/// The identifier, if the type is a bare identifier.
pub fn path_ident(ty: &syn::Type) -> Option<&syn::Ident> {
    match ty {
        syn::Type::Path(p) if p.qself.is_none() => p.path.get_ident(),
        _ => None,
    }
}

/// The type behind a `*mut T`.
pub fn pointee(ty: &syn::Type) -> Option<&syn::Type> {
    match ty {
        syn::Type::Ptr(p) if p.mutability.is_some() => Some(&p.elem),
        _ => None,
    }
}

/// The first type argument of a path ending in `name`, e.g. `T` in
/// `Option<T>` or `::core::option::Option<T>`.
pub fn argument_of<'a>(ty: &'a syn::Type, name: &str) -> Option<&'a syn::Type> {
    let syn::Type::Path(p) = ty else {
        return None;
    };
    let last = p.path.segments.last()?;
    if last.ident != name {
        return None;
    }
    let syn::PathArguments::AngleBracketed(args) = &last.arguments else {
        return None;
    };
    args.args.iter().find_map(|a| match a {
        syn::GenericArgument::Type(t) => Some(t),
        _ => None,
    })
}

/// Whether the type is `::core::ffi::<name>`.
fn is_core_ffi(ty: &syn::Type, name: &str) -> bool {
    let syn::Type::Path(p) = ty else {
        return false;
    };
    let segments: Vec<String> = p
        .path
        .segments
        .iter()
        .map(|s| s.ident.to_string())
        .collect();
    p.path.leading_colon.is_some() && segments == ["core", "ffi", name]
}

/// `*mut ::core::ffi::c_char`.
pub fn is_c_string(ty: &syn::Type) -> bool {
    pointee(ty).is_some_and(|t| is_core_ffi(t, "c_char"))
}

/// `*mut *mut ::core::ffi::c_char`.
pub fn is_c_string_array(ty: &syn::Type) -> bool {
    pointee(ty).is_some_and(is_c_string)
}

/// `*mut ::core::ffi::c_void`.
pub fn is_void_pointer(ty: &syn::Type) -> bool {
    pointee(ty).is_some_and(|t| is_core_ffi(t, "c_void"))
}

/// `::core::ffi::VaList<'_>`.
pub fn is_va_list(ty: &syn::Type) -> bool {
    let syn::Type::Path(p) = ty else {
        return false;
    };
    let segments: Vec<String> = p
        .path
        .segments
        .iter()
        .map(|s| s.ident.to_string())
        .collect();
    segments == ["core", "ffi", "VaList"]
}

/// `M` for `Option<crate::ForeignRef<M>>`.
pub fn foreign_ref(ty: &syn::Type) -> Option<&syn::Ident> {
    path_ident(argument_of(argument_of(ty, "Option")?, "ForeignRef")?)
}

/// `Option<crate::CStrRef<'_>>`.
pub fn is_c_str_ref(ty: &syn::Type) -> bool {
    let Some(syn::Type::Path(p)) = argument_of(ty, "Option") else {
        return false;
    };
    p.path.segments.last().is_some_and(|s| s.ident == "CStrRef")
}

/// `S` for `crate::Receiver<'_, S>`.
pub fn receiver(ty: &syn::Type) -> Option<&syn::Type> {
    argument_of(ty, "Receiver")
}

/// The function type in `Option<extern "C" fn(..)>`.
pub fn fn_pointer(ty: &syn::Type) -> Option<&syn::TypeBareFn> {
    match argument_of(ty, "Option")? {
        syn::Type::BareFn(f) => Some(f),
        _ => None,
    }
}

/// Mutable [`fn_pointer`].
pub fn fn_pointer_mut(ty: &mut syn::Type) -> Option<&mut syn::TypeBareFn> {
    let syn::Type::Path(p) = ty else {
        return None;
    };
    let last = p.path.segments.last_mut()?;
    if last.ident != "Option" {
        return None;
    }
    let syn::PathArguments::AngleBracketed(args) = &mut last.arguments else {
        return None;
    };
    match args.args.first_mut()? {
        syn::GenericArgument::Type(syn::Type::BareFn(f)) => Some(f),
        _ => None,
    }
}

/// A `crate::layout` type, as written by [`crate::fields`] and
/// [`crate::signatures`].
#[derive(Debug, PartialEq, Eq)]
pub enum Layout<'a> {
    Memory,
    Str,
    /// `Ref<T>`, with the pointee.
    Ref(&'a syn::Type),
    /// `Shape<N>`, with the integer type.
    Shape(&'a syn::Type),
    /// `Array<T, E>`, with the element type.
    Array(&'a syn::Type),
    /// `Ptr<T>`, with the element type.
    Ptr(&'a syn::Type),
    /// `Len`, an array argument's `size_t` count.
    Len,
    /// `Counted<C>`, an argument providing another argument's count.
    Counted(&'a syn::Type),
    /// `Context`, a callback's `void*` receiver.
    Context,
}

/// Parse a `crate::layout` field type.
pub fn layout(ty: &syn::Type) -> Option<Layout<'_>> {
    let syn::Type::Path(p) = ty else {
        return None;
    };
    let segments: Vec<String> = p
        .path
        .segments
        .iter()
        .map(|s| s.ident.to_string())
        .collect();
    let [krate, module, name] = segments.as_slice() else {
        return None;
    };
    if krate != "crate" || module != "layout" {
        return None;
    }
    Some(match name.as_str() {
        "Memory" => Layout::Memory,
        "Str" => Layout::Str,
        "Ref" => Layout::Ref(argument_of(ty, "Ref")?),
        "Shape" => Layout::Shape(argument_of(ty, "Shape")?),
        "Array" => Layout::Array(argument_of(ty, "Array")?),
        "Ptr" => Layout::Ptr(argument_of(ty, "Ptr")?),
        "Len" => Layout::Len,
        "Counted" => Layout::Counted(argument_of(ty, "Counted")?),
        "Context" => Layout::Context,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use syn::parse_quote;

    #[test]
    fn a_foreign_ref_matches_with_any_spacing_and_a_trailing_comma() {
        let wrapped: syn::Type = parse_quote!(Option<crate::ForeignRef<PntosMatrix>>);
        let plain: syn::Type = parse_quote!(Option<crate::ForeignRef<PntosMatrix>>);
        assert_eq!(
            foreign_ref(&wrapped).map(ToString::to_string).as_deref(),
            Some("PntosMatrix")
        );
        assert_eq!(
            foreign_ref(&plain).map(ToString::to_string).as_deref(),
            Some("PntosMatrix")
        );
    }

    #[test]
    fn a_string_and_a_string_array_are_distinct() {
        let one: syn::Type = parse_quote!(*mut ::core::ffi::c_char);
        let many: syn::Type = parse_quote!(*mut *mut ::core::ffi::c_char);
        assert!(is_c_string(&one) && !is_c_string_array(&one));
        assert!(is_c_string_array(&many) && !is_c_string(&many));
    }

    #[test]
    fn a_layout_field_matches_by_path() {
        let array: syn::Type = parse_quote!(crate::layout::Array<
            crate::layout::Str,
            crate::layout::Of<crate::field_of!(S, n)>,
        >);
        let elem: syn::Type = parse_quote!(crate::layout::Str);
        assert_eq!(layout(&array), Some(Layout::Array(&elem)));
        assert_eq!(layout(&elem), Some(Layout::Str));
        let other: syn::Type = parse_quote!(other::layout::Str);
        assert_eq!(layout(&other), None);
    }

    #[test]
    fn a_const_pointer_is_not_a_mut_pointer() {
        let ty: syn::Type = parse_quote!(*const ::core::ffi::c_char);
        assert!(!is_c_string(&ty));
    }
}
