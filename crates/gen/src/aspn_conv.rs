//! Generates conversions between the `aspn` types and their C structs.
//!
//! The headers specify the layout but not the meaning: `double term1`
//! doesn't show the field is optional, and `uint8_t num_obs` next to
//! `double* covariance` doesn't show the array is `num_obs`² long. That comes
//! from the ICD.
//!
//! A missing array is a null pointer and a missing optional scalar is NaN.
//! The `Arena` owning the arrays must outlive the C struct.

use std::collections::BTreeMap;

use anyhow::{Result, bail};
use proc_macro2::{Ident, Literal, Span, TokenStream, TokenTree};
use quote::quote;

use aspn_icd::Icd;
use aspn_icd::lowering::{self, Source, module_name, type_name};
use aspn_icd::model::{Base, Category, Def, Dim, FieldKind, Type};

use crate::generated::{Generated, Module};

pub fn emit_all(icd: &Icd) -> Result<Generated> {
    let headers = header_paths(icd)?;
    let mut modules = Vec::with_capacity(icd.defs().len() + 1);
    for def in icd.defs() {
        modules.push(emit_def(def, &headers)?);
    }
    modules.push(emit_dispatch(icd));
    Ok(Generated {
        root: String::new(),
        modules,
    })
}

/// Where to write the message type, which C reads from the header but the ICD
/// doesn't have.
#[derive(Default)]
struct Headers {
    /// Each def on the way to a header, with the next field to follow (`None`
    /// for the header itself). These get a `to_c_with` taking the type.
    on_path: BTreeMap<String, Option<String>>,
}

/// Find the defs on the way to each message's header.
fn header_paths(icd: &Icd) -> Result<Headers> {
    let mut out = Headers::default();
    for message in icd.messages() {
        let Some(path) = message.header_path() else {
            continue;
        };
        let mut def = message;
        for (i, segment) in path.iter().enumerate() {
            let Some(field) = def.fields.iter().find(|f| f.name == *segment) else {
                bail!("`{}` has no field `{segment}` of its header path", def.name);
            };
            let FieldKind::Typed(Type {
                base: Base::Named(next),
                ..
            }) = &field.kind
            else {
                bail!("`{}.{segment}` on a header path is not a struct", def.name);
            };
            out.on_path
                .insert(next.clone(), path.get(i + 1).map(|s| (*s).to_owned()));
            let Some(found) = icd.defs().iter().find(|d| d.name == *next) else {
                bail!(
                    "`{}.{segment}` names `{next}`, which the ICD does not define",
                    def.name
                );
            };
            def = found;
        }
    }
    Ok(out)
}

fn ident(name: &str) -> Ident {
    Ident::new(name, Span::call_site())
}

/// Generate macros that match on every ASPN message. These have to be macros
/// since each arm has a different `Repr`.
fn emit_dispatch(icd: &Icd) -> Module {
    let names: Vec<Ident> = icd
        .messages()
        .iter()
        .map(|def| ident(&type_name(&def.name)))
        .collect();
    let count = format!(" for {} types.", names.len());

    let tokens = quote! {
        //! Macros that match on every ASPN message.

        /// Run an expression on the message inside an [`aspn::Message`], with
        /// its concrete type.
        ///
        /// ```ignore
        /// let ty = pntos_abi::dispatch_message!(&message, m => to_c(m)?);
        /// ```
        #[macro_export]
        macro_rules! dispatch_message {
            ($message:expr, $binding:ident => $body:expr) => {
                match $message {
                    #(::aspn::Message::#names($binding) => $body,)*
                }
            };
        }

        /// Run an expression with `$T` bound to the type for an
        /// [`aspn::MessageType`],
        #[doc = #count]
        ///
        /// ```ignore
        /// pntos_abi::dispatch_message_type!(ty, T => read::<T>(ptr)?)
        /// ```
        #[macro_export]
        macro_rules! dispatch_message_type {
            ($ty:expr, $T:ident => $body:expr) => {
                match $ty {
                    #(::aspn::MessageType::#names => {
                        #[allow(non_camel_case_types)]
                        type $T = ::aspn::#names;
                        $body
                    })*
                }
            };
        }
    };
    Module::new("dispatch", tokens.to_string()).macro_use()
}

/// The C struct name for an ICD definition, as firehose writes it.
///
/// `type_direction_2d_to_point` becomes `Aspn23TypeDirection2DToPoint`, and
/// `measurement_TDOA_1Tx_2Rx` becomes `Aspn23MeasurementTdoa1Tx2Rx`.
pub fn c_name(icd: &str) -> String {
    let mut out = String::from("Aspn23");
    out.push_str(&c_camel(icd));
    out
}

/// [`c_name`] without the prefix, also used for enum field names:
/// `error_model` becomes `ErrorModel`.
fn c_camel(icd: &str) -> String {
    let mut out = String::new();
    for part in icd.split('_') {
        let mut chars: Vec<char> = part
            .char_indices()
            .map(|(i, c)| {
                if i == 0 {
                    c.to_ascii_uppercase()
                } else {
                    c.to_ascii_lowercase()
                }
            })
            .collect();
        for i in 1..chars.len() {
            if chars[i - 1].is_ascii_digit() && chars[i].is_ascii_alphabetic() {
                chars[i] = chars[i].to_ascii_uppercase();
            }
        }
        out.extend(chars);
    }
    out
}

/// A C field name: firehose lowercases them, so `IMU_type` becomes
/// `imu_type`.
pub(crate) fn c_field(icd: &str) -> String {
    icd.to_lowercase()
}

/// How `to_c` sets a field: in the struct literal, or with a statement on the
/// build `b`.
enum Write {
    Literal(TokenStream),
    Build(TokenStream),
    /// An array, which makes `finish` fallible.
    Array(TokenStream),
}

/// `field_of!` for a field of `def`'s C struct.
fn frt(def: &Def, c_field_name: &str) -> TokenStream {
    let s = ident(&c_name(&def.name));
    let f = ident(c_field_name);
    quote!(crate::field_of!(sys::#s, #f))
}

/// How `to_c` sets one field.
fn to_c_field(def: &Def, field_name: &str, ty: &Type) -> Result<Write> {
    let c = ident(&c_field(field_name));
    let f = ident(field_name);
    let frt = frt(def, &c_field(field_name));
    let def_name = &def.name;

    let array =
        |values: TokenStream| Write::Array(quote! { let b = b.array::<#frt, _, _>(#values); });

    Ok(match (ty.dims.as_slice(), ty.optional) {
        ([], false) => match &ty.base {
            Base::Named(_) => Write::Build(quote! {
                let b = b.nest::<#frt>(self.#f.to_c(arena)?);
            }),
            Base::Str => Write::Build(quote! {
                let text = arena.alloc_str(&self.#f).ok_or(AbiError::InteriorNul {
                    def: #def_name,
                    field: #field_name,
                })?;
                let b = b.str::<#frt>(Some(text));
            }),
            _ => Write::Literal(quote!(#c: self.#f,)),
        },
        // A `double` can't be null, so NaN means missing.
        ([], true) => {
            let t = float_ty(&ty.base)?;
            Write::Literal(quote!(#c: self.#f.unwrap_or(#t::NAN),))
        }

        // Fixed-size arrays are inline.
        ([Dim::Fixed(_)], false) | ([Dim::Fixed(_), Dim::Fixed(_)], false) => {
            Write::Literal(quote!(#c: self.#f,))
        }
        ([Dim::Fixed(n)], true) => {
            let t = float_ty(&ty.base)?;
            let n = Literal::usize_unsuffixed(*n);
            Write::Literal(quote!(#c: self.#f.unwrap_or([#t::NAN; #n]),))
        }
        ([Dim::Fixed(n), Dim::Fixed(_)], true) => {
            let t = float_ty(&ty.base)?;
            let n = Literal::usize_unsuffixed(*n);
            Write::Literal(quote!(#c: self.#f.unwrap_or([[#t::NAN; #n]; #n]),))
        }

        // Dynamic arrays go in the arena. Missing is null.
        ([Dim::Field(_)], false) => match &ty.base {
            Base::Named(_) => Write::Array(quote! {
                let built = self.#f
                    .iter()
                    .map(|v| v.to_c(arena))
                    .collect::<Result<Vec<_>, _>>()?;
                let b = b.array::<#frt, _, _>(arena.alloc_built(built));
            }),
            _ => array(quote!(arena.alloc(self.#f.to_vec()))),
        },
        ([Dim::Field(_)], true) => array(quote! {
            match &self.#f {
                Some(v) => arena.alloc(v.to_vec()),
                None => &[],
            }
        }),
        ([Dim::Field(_), Dim::Field(_)], false) => {
            array(quote!(arena.alloc(self.#f.as_slice().to_vec())))
        }
        ([Dim::Field(_), Dim::Field(_)], true) => array(quote! {
            match &self.#f {
                Some(v) => arena.alloc(v.as_slice().to_vec()),
                None => &[],
            }
        }),

        (other, _) => bail!("{}::{field_name}: unsupported shape {other:?}", def.name),
    })
}

/// Whether `tokens` contain the identifier `name` anywhere.
fn mentions(tokens: &TokenStream, name: &str) -> bool {
    tokens.clone().into_iter().any(|t| match t {
        TokenTree::Ident(i) => i == name,
        TokenTree::Group(g) => mentions(&g.stream(), name),
        _ => false,
    })
}

fn float_ty(base: &Base) -> Result<Ident> {
    Ok(ident(match base {
        Base::Float(32) => "f32",
        Base::Float(64) => "f64",
        other => bail!("optional `{other}` has no absent representation"),
    }))
}

/// How `from_c` reads one field.
fn from_c_field(def: &Def, field_name: &str, ty: &Type) -> Result<TokenStream> {
    let c = ident(&c_field(field_name));
    let f = ident(field_name);
    let def_name = &def.name;
    let frt = frt(def, &c_field(field_name));
    let values = quote!(crate::layout::array::<#frt, _, _>(c));

    let read = |reader: TokenStream| {
        quote! {
            let #f = #reader(#values, #def_name, #field_name)?;
        }
    };
    let matrix = |reader: TokenStream, dim: &str| {
        let n = ident(&c_field(dim));
        quote! {
            let #f = #reader(#values, c.#n.get() as usize, #def_name, #field_name)?;
        }
    };

    Ok(match (ty.dims.as_slice(), ty.optional) {
        ([], false) => match &ty.base {
            Base::Named(n) => {
                let t = ident(&type_name(n));
                quote!(let #f = #t::from_c(&c.#c)?;)
            }
            Base::Str => quote! {
                let #f = crate::read_str(&c.#c, #def_name, #field_name)?;
            },
            _ => quote!(let #f = c.#c;),
        },
        ([], true) => quote! {
            let #f = if c.#c.is_nan() { None } else { Some(c.#c) };
        },

        ([Dim::Fixed(_)], false) | ([Dim::Fixed(_), Dim::Fixed(_)], false) => {
            quote!(let #f = c.#c;)
        }
        ([Dim::Fixed(_)], true) => quote! {
            let #f = if c.#c.iter().all(|v| v.is_nan()) { None } else { Some(c.#c) };
        },
        ([Dim::Fixed(_), Dim::Fixed(_)], true) => quote! {
            let #f = if c.#c.iter().flatten().all(|v| v.is_nan()) { None } else { Some(c.#c) };
        },

        ([Dim::Field(_)], false) => match &ty.base {
            Base::Named(t) => {
                let t = ident(&type_name(t));
                read(quote!(crate::read_structs::<_, #t>))
            }
            _ => read(quote!(crate::read_slice)),
        },
        ([Dim::Field(_)], true) => read(quote!(crate::read_opt_slice)),
        ([Dim::Field(e), Dim::Field(_)], false) => matrix(quote!(crate::read_matrix), e),
        ([Dim::Field(e), Dim::Field(_)], true) => matrix(quote!(crate::read_opt_matrix), e),

        (other, _) => bail!("{}::{field_name}: unsupported shape {other:?}", def.name),
    })
}

fn emit_def(def: &Def, headers: &Headers) -> Result<Module> {
    let canonical = ident(&type_name(&def.name));
    let c_struct = ident(&c_name(&def.name));
    let def_name = &def.name;
    let lowered = lowering::lower(def)?;

    // Which field gets the message type, and what type.
    let on_path = headers.on_path.get(&def.name);
    let message_type: Option<(&str, TokenStream)> = match (def.header_path(), on_path) {
        (Some(path), _) => {
            let constant = ident(&format!("ASPN_{}", def.name.to_uppercase()));
            Some((path[0], quote!(sys::Aspn23MessageType::#constant)))
        }
        (None, Some(Some(next))) => Some((next.as_str(), quote!(message_type))),
        (None, _) => None,
    };

    let mut literal = Vec::new();
    let mut writes = Vec::new();
    let mut arrays = false;
    if on_path == Some(&None) {
        // This is the header.
        literal.push(quote!(message_type,));
    }
    let mut from_c = Vec::new();
    let mut constructed: Vec<TokenStream> = Vec::new();

    for field in &def.fields {
        let name = &field.name;
        let f = ident(name);
        let cf = ident(&c_field(name));
        let frt = frt(def, &c_field(name));

        match &field.kind {
            FieldKind::Enum { .. } => {
                let enum_ty = ident(&lowering::enum_name(def, field));
                literal.push(quote!(#cf: self.#f.ordinal() as _,));
                from_c.push(quote! {
                    let #f = u8::try_from(c.#cf)
                        .ok()
                        .and_then(#enum_ty::from_ordinal)
                        .ok_or(AbiError::EnumOutOfRange {
                            def: #def_name,
                            field: #name,
                            value: c.#cf as u64,
                        })?;
                });
                constructed.push(quote!(#f));
            }
            FieldKind::Typed(ty) => {
                if let Some(extent) = lowered.extent(name) {
                    // Counts are set from their arrays.
                    let value = match extent.source {
                        Source::Rows(rows) => {
                            let rows = ident(rows);
                            quote!(self.#rows.len())
                        }
                        Source::Len(array) => {
                            let array = ident(array);
                            quote!(self.#array.len())
                        }
                        Source::Dim(matrix) => {
                            let matrix = ident(matrix);
                            quote!(self.#matrix.dim())
                        }
                        Source::Field => quote!(self.#f as usize),
                    };
                    writes.push(quote! {
                        let b = b.shape::<#frt, _>(crate::extent(#value, #def_name, #name)?)?;
                    });
                    if extent.kept {
                        if !matches!(ty.base, Base::Uint(_)) {
                            bail!("extent `{name}` is not unsigned");
                        }
                        // Already the right width.
                        from_c.push(quote!(let #f = c.#cf.get();));
                        constructed.push(quote!(#f));
                    }
                    continue;
                }

                // Rust has an array of rows. C has a separate array per
                // column.
                if let Some(rows) = lowered.rows_of(name) {
                    arrays = true;
                    let rows_field = ident(rows.field);
                    if matches!(ty.base, Base::Named(_)) {
                        writes.push(quote! {
                            let built = self.#rows_field
                                .iter()
                                .map(|row| row.#f.to_c(arena))
                                .collect::<Result<Vec<_>, _>>()?;
                            let b = b.array::<#frt, _, _>(arena.alloc_built(built));
                        });
                    } else {
                        writes.push(quote! {
                            let b = b.array::<#frt, _, _>(
                                arena.alloc(self.#rows_field.iter().map(|row| row.#f).collect()),
                            );
                        });
                    }
                    from_c.push(from_c_field(def, name, ty)?);
                    if rows.members[0] == name.as_str() {
                        let members: Vec<Ident> = rows.members.iter().map(|m| ident(m)).collect();
                        let row = ident(&lowering::row_name(def, rows));
                        constructed.push(quote! {
                            #rows_field: {
                                #(let mut #members = #members.into_vec().into_iter();)*
                                core::iter::from_fn(|| Some(#row { #(#members: #members.next()?),* })).collect()
                            }
                        });
                    }
                    continue;
                }

                match message_type.as_ref().filter(|(field, _)| field == name) {
                    Some((_, value)) => writes.push(quote! {
                        let b = b.nest::<#frt>(crate::aspn_cabi::Headed::to_c_with(&self.#f, arena, #value)?);
                    }),
                    None => match to_c_field(def, name, ty)? {
                        Write::Literal(t) => literal.push(t),
                        Write::Build(t) => writes.push(t),
                        Write::Array(t) => {
                            arrays = true;
                            writes.push(t);
                        }
                    },
                }
                from_c.push(from_c_field(def, name, ty)?);
                constructed.push(quote!(#f));
            }
        }
    }

    let module_doc = format!(" C conversions for `{}`.", def.name);
    let uses_arena = writes.iter().any(|t| mentions(t, "arena"));
    let arena = if uses_arena {
        ident("arena")
    } else {
        ident("_arena")
    };
    let vec_use = writes.iter().any(|t| mentions(t, "Vec")).then(|| {
        quote!(
            use alloc::vec::Vec;
        )
    });
    let snake = def
        .fields
        .iter()
        .any(|f| f.name.chars().any(|c| c.is_ascii_uppercase()))
        .then(|| quote!(#[allow(non_snake_case)]));

    let finish = if arrays {
        quote!(Ok(b.finish()?))
    } else {
        quote!(Ok(b.finish()))
    };
    // Statements set whatever the literal doesn't.
    let rest = (!writes.is_empty()).then(|| quote!(..Default::default()));
    let build = quote! {
        let b = crate::layout::Build::new(sys::#c_struct {
            #(#literal)*
            #rest
        });
        #(#writes)*
        #finish
    };
    let to_c = match on_path {
        Some(_) => quote! {
            fn to_c<'a>(&self, arena: &'a Arena) -> Result<Built<'a, Self::Repr>, AbiError> {
                crate::aspn_cabi::Headed::to_c_with(self, arena, sys::Aspn23MessageType::ASPN_UNDEFINED)
            }
        },
        None => quote! {
            fn to_c<'a>(&self, #arena: &'a Arena) -> Result<Built<'a, Self::Repr>, AbiError> {
                // C reads each array by its count, so validate first.
                self.validate().map_err(AbiError::Invalid)?;
                #build
            }
        },
    };
    let to_c_with = on_path.map(|_| {
        quote! {
            impl crate::aspn_cabi::Headed for #canonical {
                fn to_c_with<'a>(
                    &self,
                    #arena: &'a Arena,
                    message_type: sys::Aspn23MessageType::Type,
                ) -> Result<Built<'a, sys::#c_struct>, AbiError> {
                    self.validate().map_err(AbiError::Invalid)?;
                    #build
                }
            }
        }
    });

    let tagged = (def.category != Category::Type).then(|| {
        quote! {
            impl crate::message::Tagged for sys::#c_struct {
                const TYPE: pntos_api::PntosMessageType = pntos_api::PntosMessageType::Aspn(
                    <#canonical as aspn::AspnMessage>::MESSAGE_TYPE,
                );
            }
        }
    });

    let tokens = quote! {
        #![doc = #module_doc]

        #vec_use
        use aspn::*;

        use crate::layout::Built;
        use crate::{AbiError, Arena, CAbi, sys};

        impl CAbi for #canonical {
            type Repr = sys::#c_struct;

            #to_c

            #snake
            fn from_c(c: &Self::Repr) -> Result<Self, AbiError> {
                #(#from_c)*
                Ok(Self { #(#constructed),* })
            }
        }

        #to_c_with

        #tagged
    };
    Ok(Module::new(module_name(&def.name), tokens.to_string()))
}
