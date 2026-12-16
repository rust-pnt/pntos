//! Encodes pntOS's ownership and calling rules in the function pointer types.
//!
//! A managed pointer (one whose struct starts with a `PntosManagedMemory*`)
//! hands one reference to whoever receives it, as an argument or a return
//! value. These become `Option<crate::ForeignRef<M>>`, which has the same ABI
//! as a nullable pointer.
//!
//! A vtable method's first argument is its receiver, which isn't handed over.
//! Function pointers in argument lists are callbacks, with no receiver.
//!
//! In methods of managed structs:
//!
//! - the receiver becomes `crate::Receiver<'_, S>`,
//! - a string becomes `Option<crate::CStrRef<'_>>`,
//! - a managed return value becomes `Option<crate::ForeignRef<M>>`.
//!
//! - an array `T* x` with its count `size_t num_x` becomes
//!   `crate::layout::Ptr<'x, T>` and `crate::layout::Len<'x>`, with `'x` in
//!   the `for<..>` binder of the function type,
//! - an array with one entry per plugin in a plugin array argument becomes a
//!   `Ptr<'x, T>`, and the plugin array a `Counted<'x, _>`.
//!
//! Every array gets its own lifetime, so it can't be read with another
//! array's count, and Rust callers can only make the pair with
//! `crate::layout::lend`.
//!
//! - a `void* receiver` and its callback become
//!   `crate::layout::Context<'receiver>` and a function taking it, with the
//!   callback's own strings and arrays typed as above.
//!
//! A method whose arguments all have safe types becomes a safe
//! `extern "C" fn`. One with a stray `void*` or a `va_list` stays `unsafe`.
//!
//! # `va_list`
//!
//! `log_fmt` takes a `va_list`, which is opaque in C, so bindgen writes it
//! differently per target:
//!
//! | target | what bindgen writes |
//! |---|---|
//! | x86-64 System V | `*mut __va_list_tag` (it's a one-element array, which decays to a pointer) |
//! | AArch64 | `va_list`, a four-word struct, by value |
//!
//! Replacing either with [`core::ffi::VaList`] keeps the ABI, since rustc
//! passes it the target's way.

use std::collections::BTreeSet;

use syn::visit_mut::VisitMut;

use proc_macro2::Span;
use syn::parse_quote;

use crate::types::{
    fn_pointer, fn_pointer_mut, is_c_string, is_c_string_array, is_va_list, is_void_pointer,
    path_ident, pointee,
};

/// String array arguments with one entry per plugin in a `PntosPluginArray`
/// argument.
pub(crate) const PLUGIN_PARALLEL: &[(&str, &str)] = &[("plugin_resources_locations", "plugins")];

/// Retype the function pointers of bindgen's output.
pub(crate) fn retype_file(file: &mut syn::File) {
    let managed = managed_types(file);
    Retype { managed: &managed }.visit_file_mut(file);
}

/// The managed structs.
fn managed_types(file: &syn::File) -> BTreeSet<syn::Ident> {
    let first: Vec<(&syn::Ident, &syn::Type)> = file
        .items
        .iter()
        .filter_map(|item| match item {
            syn::Item::Struct(s) => Some((&s.ident, &s.fields.iter().next()?.ty)),
            _ => None,
        })
        .collect();

    let memory: syn::Type = syn::parse_quote!(*mut PntosManagedMemory);
    let mut out: BTreeSet<syn::Ident> = first
        .iter()
        .filter(|(name, ty)| name.to_string().starts_with("Pntos") && **ty == memory)
        .map(|(n, _)| (*n).clone())
        .collect();
    // A struct can't contain itself, so this terminates.
    loop {
        let grown: Vec<syn::Ident> = first
            .iter()
            .filter(|(name, ty)| {
                !out.contains(*name) && path_ident(ty).is_some_and(|i| out.contains(i))
            })
            .map(|(n, _)| (*n).clone())
            .collect();
        if grown.is_empty() {
            return out;
        }
        out.extend(grown);
    }
}

/// Whether this is one of bindgen's spellings of `va_list`.
fn is_bindgen_va_list(ty: &syn::Type) -> bool {
    let named = |ty: &syn::Type, name: &str| path_ident(ty).is_some_and(|i| i == name);
    named(ty, "va_list") || pointee(ty).is_some_and(|t| named(t, "__va_list_tag"))
}

/// Add `lifetimes` to the `for<..>` binder of `f`.
fn bind(f: &mut syn::TypeBareFn, lifetimes: Vec<syn::Lifetime>) {
    if lifetimes.is_empty() {
        return;
    }
    let binder = f.lifetimes.get_or_insert_with(|| parse_quote!(for<>));
    for l in lifetimes {
        binder.lifetimes.push(parse_quote!(#l));
    }
}

struct Retype<'a> {
    managed: &'a BTreeSet<syn::Ident>,
}

impl Retype<'_> {
    /// `M`, if the type is `*mut M` and `M` is managed.
    fn managed_ptr(&self, ty: &syn::Type) -> Option<syn::Ident> {
        let m = path_ident(pointee(ty)?)?;
        self.managed.contains(m).then(|| m.clone())
    }

    /// Retype managed and `va_list` arguments. `receiver` is true for struct
    /// fields, whose first argument isn't handed over.
    fn transfers(&self, f: &mut syn::TypeBareFn, receiver: bool) {
        for arg in f.inputs.iter_mut().skip(usize::from(receiver)) {
            if let Some(m) = self.managed_ptr(&arg.ty) {
                arg.ty = syn::parse_quote!(Option<crate::ForeignRef<#m>>);
            } else if is_bindgen_va_list(&arg.ty) {
                arg.ty = syn::parse_quote!(::core::ffi::VaList<'_>);
            } else if let Some(inner) = fn_pointer_mut(&mut arg.ty) {
                self.transfers(inner, false);
            }
        }
    }

    /// Whether every argument after the receiver, and the return type, is
    /// impossible to misuse from safe code.
    fn safe_shape(&self, f: &syn::TypeBareFn) -> bool {
        let param_ok = |ty: &syn::Type| match ty {
            syn::Type::Ptr(_) => is_c_string(ty),
            syn::Type::Path(_) => {
                !is_va_list(ty) && fn_pointer(ty).is_none_or(|g| g.unsafety.is_none())
            }
            _ => false,
        };
        let ret_ok = match &f.output {
            syn::ReturnType::Default => true,
            syn::ReturnType::Type(_, ty) => pointee(ty).is_none() || self.managed_ptr(ty).is_some(),
        };
        f.variadic.is_none() && ret_ok && f.inputs.iter().skip(1).all(|a| param_ok(&a.ty))
    }

    /// Give each array argument and its count a shared lifetime named after
    /// the array. An array without a count stays a raw pointer, keeping the
    /// method `unsafe`.
    fn brand_arrays(&self, f: &mut syn::TypeBareFn) {
        let names: Vec<String> = f
            .inputs
            .iter()
            .map(|a| {
                a.name
                    .as_ref()
                    .map_or_else(String::new, |(n, _)| n.to_string())
            })
            .collect();
        let mut brands: Vec<syn::Lifetime> = Vec::new();
        for i in 1..f.inputs.len() {
            let ty = &f.inputs[i].ty;
            let elem: syn::Type = if is_c_string_array(ty) {
                parse_quote!(Option<crate::CStrRef<'_>>)
            } else if is_c_string(ty) || is_void_pointer(ty) {
                continue;
            } else if let Some(elem) = pointee(ty) {
                elem.clone()
            } else {
                continue;
            };
            let name = &names[i];
            let id = syn::Lifetime::new(&format!("'{name}"), Span::call_site());
            let count = format!("num_{name}");
            let partner = PLUGIN_PARALLEL
                .iter()
                .find(|(array, _)| array == name)
                .map(|(_, plugins)| *plugins);
            if let Some(j) = names.iter().position(|n| *n == count) {
                f.inputs[j].ty = parse_quote!(crate::layout::Len<#id>);
            } else if let Some(j) = partner.and_then(|p| names.iter().position(|n| n == p)) {
                let plugins = f.inputs[j].ty.clone();
                f.inputs[j].ty = parse_quote!(crate::layout::Counted<#id, #plugins>);
            } else {
                continue;
            }
            f.inputs[i].ty = parse_quote!(crate::layout::Ptr<#id, #elem>);
            brands.push(id);
        }
        bind(f, brands);
    }

    /// Give a `void*` receiver and its callback a shared lifetime named after
    /// the receiver, and type the callback.
    fn brand_callback(&self, f: &mut syn::TypeBareFn) {
        let context = f.inputs.iter().skip(1).position(|a| is_void_pointer(&a.ty));
        let callback = f.inputs.iter().skip(1).position(|a| {
            fn_pointer(&a.ty)
                .is_some_and(|g| g.inputs.first().is_some_and(|r| is_void_pointer(&r.ty)))
        });
        let (Some(context), Some(callback)) = (context, callback) else {
            return;
        };
        let name = f.inputs[context + 1]
            .name
            .as_ref()
            .map_or_else(|| "receiver".to_owned(), |(n, _)| n.to_string());
        let id = syn::Lifetime::new(&format!("'{name}"), Span::call_site());
        let branded: syn::Type = parse_quote!(crate::layout::Context<#id>);
        f.inputs[context + 1].ty = branded.clone();

        let g = fn_pointer_mut(&mut f.inputs[callback + 1].ty)
            .expect("`callback` is the position of a function pointer");
        g.inputs[0].ty = branded;
        for arg in g.inputs.iter_mut().skip(1) {
            if is_c_string(&arg.ty) {
                arg.ty = parse_quote!(Option<crate::CStrRef<'_>>);
            }
        }
        self.brand_arrays(g);
        if self.safe_shape(g) {
            g.unsafety = None;
        }
        bind(f, vec![id]);
    }

    /// Type a managed struct method's receiver, strings, arrays and return
    /// value, and drop `unsafe` if everything is safe.
    fn type_method(&self, f: &mut syn::TypeBareFn) {
        self.brand_callback(f);
        self.brand_arrays(f);
        if self.safe_shape(f) {
            f.unsafety = None;
        }
        let mut inputs = f.inputs.iter_mut();
        if let Some(receiver) = inputs.next()
            && let Some(s) = pointee(&receiver.ty).cloned()
        {
            receiver.ty = syn::parse_quote!(crate::Receiver<'_, #s>);
        }
        for arg in inputs {
            if is_c_string(&arg.ty) {
                arg.ty = syn::parse_quote!(Option<crate::CStrRef<'_>>);
            }
        }
        if let syn::ReturnType::Type(_, ty) = &mut f.output
            && let Some(m) = self.managed_ptr(ty)
        {
            **ty = syn::parse_quote!(Option<crate::ForeignRef<#m>>);
        }
    }
}

impl VisitMut for Retype<'_> {
    /// A function pointer `type` alias (from a header `typedef`), whose
    /// receiver is the struct with that field.
    fn visit_item_type_mut(&mut self, t: &mut syn::ItemType) {
        let Some(f) = fn_pointer_mut(&mut t.ty) else {
            return;
        };
        let managed_receiver = f
            .inputs
            .first()
            .and_then(|r| self.managed_ptr(&r.ty))
            .is_some();
        if !managed_receiver {
            return;
        }
        self.transfers(f, true);
        self.type_method(f);
    }

    fn visit_item_struct_mut(&mut self, s: &mut syn::ItemStruct) {
        if !s.ident.to_string().starts_with("Pntos") {
            return;
        }
        let managed = self.managed.contains(&s.ident);
        for field in &mut s.fields {
            let Some(f) = fn_pointer_mut(&mut field.ty) else {
                continue;
            };
            self.transfers(f, true);
            // Tables like `PntosMessageStreamConfig` take a managed receiver,
            // so treat them as its methods.
            let receiver = f
                .inputs
                .first()
                .is_some_and(|r| self.managed_ptr(&r.ty).is_some());
            if managed || receiver {
                self.type_method(f);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use syn::parse_quote;

    fn retyped() -> syn::File {
        let mut file: syn::File = parse_quote! {
            pub struct PntosManagedMemory {
                pub inc_ref: ::core::option::Option<unsafe extern "C" fn(self_: *mut ::core::ffi::c_void)>,
            }
            pub struct PntosMessage {
                pub memory: *mut PntosManagedMemory,
            }
            pub struct PntosCommonFusionStrategy {
                pub memory: *mut PntosManagedMemory,
            }
            pub struct PntosStandardFusionStrategy {
                pub common: PntosCommonFusionStrategy,
            }
            pub type PntosKeyValueStoreCallback = ::core::option::Option<
                unsafe extern "C" fn(self_: *mut PntosKeyValueStore, x: *mut PntosMessage) -> *mut PntosMessage,
            >;
            pub struct PntosKeyValueStore {
                pub memory: *mut PntosManagedMemory,
                pub set_message: ::core::option::Option<
                    unsafe extern "C" fn(
                        self_: *mut PntosKeyValueStore,
                        key: *mut ::core::ffi::c_char,
                        message: *mut PntosMessage,
                    ),
                >,
                pub get_message: ::core::option::Option<
                    unsafe extern "C" fn(self_: *mut PntosKeyValueStore) -> *mut PntosMessage,
                >,
                pub set_doubles: ::core::option::Option<
                    unsafe extern "C" fn(self_: *mut PntosKeyValueStore, values: *mut f64, num_values: usize),
                >,
                pub set_bytes: ::core::option::Option<
                    unsafe extern "C" fn(self_: *mut PntosKeyValueStore, bytes: *mut u8),
                >,
                pub take_control: ::core::option::Option<
                    unsafe extern "C" fn(
                        self_: *mut PntosKeyValueStore,
                        plugins: *mut PntosMessage,
                        plugin_resources_locations: *mut *mut ::core::ffi::c_char,
                    ),
                >,
                pub log_fmt: ::core::option::Option<
                    unsafe extern "C" fn(
                        self_: *mut PntosKeyValueStore,
                        fmt: *mut ::core::ffi::c_char,
                        args: *mut __va_list_tag,
                    ),
                >,
                pub log_fmt_aarch64: ::core::option::Option<
                    unsafe extern "C" fn(self_: *mut PntosKeyValueStore, args: va_list),
                >,
                pub request_notify: ::core::option::Option<
                    unsafe extern "C" fn(
                        self_: *mut PntosKeyValueStore,
                        receiver: *mut ::core::ffi::c_void,
                        callback: ::core::option::Option<
                            unsafe extern "C" fn(
                                receiver: *mut ::core::ffi::c_void,
                                modified_group: *mut ::core::ffi::c_char,
                                modified_keys: *mut *mut ::core::ffi::c_char,
                                num_modified_keys: usize,
                                modified_values: *mut PntosKeyValueStore,
                            ),
                        >,
                    ) -> bool,
                >,
            }
        };
        retype_file(&mut file);
        file
    }

    fn field(file: &syn::File, strukt: &str, field: &str) -> syn::Type {
        file.items
            .iter()
            .find_map(|item| match item {
                syn::Item::Struct(s) if s.ident == strukt => s
                    .fields
                    .iter()
                    .find(|f| f.ident.as_ref().is_some_and(|i| i == field))
                    .map(|f| f.ty.clone()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no field `{strukt}.{field}`"))
    }

    fn kv(name: &str) -> syn::Type {
        field(&retyped(), "PntosKeyValueStore", name)
    }

    /// Drop trailing commas, which `syn` keeps and compares.
    struct NoTrailing;

    impl VisitMut for NoTrailing {
        fn visit_type_bare_fn_mut(&mut self, f: &mut syn::TypeBareFn) {
            f.inputs = f.inputs.clone().into_iter().collect();
            syn::visit_mut::visit_type_bare_fn_mut(self, f);
        }

        fn visit_angle_bracketed_generic_arguments_mut(
            &mut self,
            a: &mut syn::AngleBracketedGenericArguments,
        ) {
            a.args = a.args.clone().into_iter().collect();
            syn::visit_mut::visit_angle_bracketed_generic_arguments_mut(self, a);
        }
    }

    #[track_caller]
    fn assert_same(mut got: syn::Type, mut expected: syn::Type) {
        NoTrailing.visit_type_mut(&mut got);
        NoTrailing.visit_type_mut(&mut expected);
        assert_eq!(got, expected);
    }

    #[test]
    fn a_struct_that_begins_with_a_managed_struct_is_managed() {
        let names: BTreeSet<String> = managed_types(&retyped())
            .iter()
            .map(ToString::to_string)
            .collect();
        let expected = [
            "PntosCommonFusionStrategy",
            "PntosKeyValueStore",
            "PntosMessage",
            "PntosStandardFusionStrategy",
        ];
        assert_eq!(names, expected.map(String::from).into());
    }

    #[test]
    fn a_method_with_safe_parameters_becomes_safe() {
        let expected: syn::Type = parse_quote! {
            ::core::option::Option<
                extern "C" fn(
                    self_: crate::Receiver<'_, PntosKeyValueStore>,
                    key: Option<crate::CStrRef<'_>>,
                    message: Option<crate::ForeignRef<PntosMessage>>,
                ),
            >
        };
        assert_same(kv("set_message"), expected);
    }

    #[test]
    fn a_managed_return_value_transfers() {
        let expected: syn::Type = parse_quote! {
            ::core::option::Option<
                extern "C" fn(self_: crate::Receiver<'_, PntosKeyValueStore>)
                    -> Option<crate::ForeignRef<PntosMessage>>,
            >
        };
        assert_same(kv("get_message"), expected);
    }

    #[test]
    fn an_array_and_its_count_share_a_brand_and_the_method_becomes_safe() {
        let expected: syn::Type = parse_quote! {
            ::core::option::Option<
                for<'values> extern "C" fn(
                    self_: crate::Receiver<'_, PntosKeyValueStore>,
                    values: crate::layout::Ptr<'values, f64>,
                    num_values: crate::layout::Len<'values>
                ),
            >
        };
        assert_same(kv("set_doubles"), expected);
    }

    #[test]
    fn an_array_with_no_count_stays_a_pointer_and_the_method_stays_unsafe() {
        let expected: syn::Type = parse_quote! {
            ::core::option::Option<
                unsafe extern "C" fn(
                    self_: crate::Receiver<'_, PntosKeyValueStore>,
                    bytes: *mut u8
                ),
            >
        };
        assert_same(kv("set_bytes"), expected);
    }

    #[test]
    fn an_array_with_an_entry_for_each_plugin_shares_a_brand_with_the_plugins() {
        let expected: syn::Type = parse_quote! {
            ::core::option::Option<
                for<'plugin_resources_locations> extern "C" fn(
                    self_: crate::Receiver<'_, PntosKeyValueStore>,
                    plugins: crate::layout::Counted<
                        'plugin_resources_locations,
                        Option<crate::ForeignRef<PntosMessage>>
                    >,
                    plugin_resources_locations: crate::layout::Ptr<
                        'plugin_resources_locations,
                        Option<crate::CStrRef<'_>>
                    >
                ),
            >
        };
        assert_same(kv("take_control"), expected);
    }

    #[test]
    fn each_va_list_spelling_becomes_va_list_and_the_method_stays_unsafe() {
        let x86: syn::Type = parse_quote! {
            ::core::option::Option<
                unsafe extern "C" fn(
                    self_: crate::Receiver<'_, PntosKeyValueStore>,
                    fmt: Option<crate::CStrRef<'_>>,
                    args: ::core::ffi::VaList<'_>
                ),
            >
        };
        let aarch64: syn::Type = parse_quote! {
            ::core::option::Option<
                unsafe extern "C" fn(
                    self_: crate::Receiver<'_, PntosKeyValueStore>,
                    args: ::core::ffi::VaList<'_>
                ),
            >
        };
        assert_same(kv("log_fmt"), x86);
        assert_same(kv("log_fmt_aarch64"), aarch64);
    }

    #[test]
    fn a_callback_shares_a_brand_with_its_receiver_and_its_parameters_are_typed() {
        let expected: syn::Type = parse_quote! {
            ::core::option::Option<
                for<'receiver> extern "C" fn(
                    self_: crate::Receiver<'_, PntosKeyValueStore>,
                    receiver: crate::layout::Context<'receiver>,
                    callback: ::core::option::Option<
                        for<'modified_keys> extern "C" fn(
                            receiver: crate::layout::Context<'receiver>,
                            modified_group: Option<crate::CStrRef<'_>>,
                            modified_keys: crate::layout::Ptr<
                                'modified_keys,
                                Option<crate::CStrRef<'_>>
                            >,
                            num_modified_keys: crate::layout::Len<'modified_keys>,
                            modified_values: Option<crate::ForeignRef<PntosKeyValueStore>>,
                        ),
                    >,
                ) -> bool,
            >
        };
        assert_same(kv("request_notify"), expected);
    }

    #[test]
    fn an_alias_with_a_managed_receiver_is_a_method() {
        let alias = retyped()
            .items
            .into_iter()
            .find_map(|item| match item {
                syn::Item::Type(t) if t.ident == "PntosKeyValueStoreCallback" => Some(*t.ty),
                _ => None,
            })
            .expect("the alias");
        let expected: syn::Type = parse_quote! {
            ::core::option::Option<
                extern "C" fn(
                    self_: crate::Receiver<'_, PntosKeyValueStore>,
                    x: Option<crate::ForeignRef<PntosMessage>>
                ) -> Option<crate::ForeignRef<PntosMessage>>,
            >
        };
        assert_same(alias, expected);
    }

    #[test]
    fn the_memory_table_is_untouched() {
        let expected: syn::Type = parse_quote! {
            ::core::option::Option<unsafe extern "C" fn(self_: *mut ::core::ffi::c_void)>
        };
        assert_same(field(&retyped(), "PntosManagedMemory", "inc_ref"), expected);
    }
}
