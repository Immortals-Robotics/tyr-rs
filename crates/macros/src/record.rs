//! `#[derive(Record)]`.
//!
//! Accepts structs (named, tuple or unit) and enums whose variants are any of those. Every
//! field must itself be a `Record`; type parameters get that bound. A struct is its fields
//! back to back. An enum is a `u8` tag and then the fields of that variant, zero-filled to
//! the size of the largest one. The tag is the variant's Rust discriminant, so
//! `enum E { A = 3, B }` has the tags 3 and 4.
//!
//! Offsets are only known to the compiler (`<T as Record>::SIZE`), so the generated code
//! walks the fields with a running offset that folds away at compile time.

use proc_macro2::{Ident, TokenStream};
use quote::{format_ident, quote};
use syn::ext::IdentExt;
use syn::spanned::Spanned;
use syn::{Attribute, Data, DeriveInput, Error, Expr, ExprLit, Fields, Lit, Member, Result, Type, Variant};

pub(crate) fn expand(input: TokenStream) -> TokenStream {
    syn::parse2(input).and_then(derive).unwrap_or_else(Error::into_compile_error)
}

/// The generated pieces for one struct or one enum variant.
struct Payload<'a> {
    members: Vec<Member>,
    /// Local names for the fields, usable for any kind of field list.
    locals: Vec<Ident>,
    types: Vec<&'a Type>,
}

impl<'a> Payload<'a> {
    fn new(fields: &'a Fields) -> Result<Self> {
        for field in fields {
            reject_attributes(&field.attrs)?;
        }
        Ok(Self {
            members: fields.members().collect(),
            locals: (0..fields.len()).map(|index| format_ident!("__field{index}")).collect(),
            types: fields.iter().map(|field| &field.ty).collect(),
        })
    }

    /// `path { x: __field0, y: __field1 }`, which is both a pattern and an expression and
    /// is also valid for tuple (`0: __field0`) and unit variants.
    fn braces(&self, path: &TokenStream) -> TokenStream {
        let (members, locals) = (&self.members, &self.locals);
        quote!(#path { #(#members: #locals),* })
    }

    /// Folds the `MEM` of every field into `__hash`.
    fn memory(&self) -> TokenStream {
        let mems = self.types.iter().map(|ty| constant(ty, "MEM"));
        quote!(#(__hash.write(&#mems.to_le_bytes());)*)
    }

    fn size(&self) -> TokenStream {
        let sizes = self.types.iter().map(|ty| constant(ty, "SIZE"));
        quote!((0usize #(+ #sizes)*))
    }

    /// A `&[FieldDesc]` whose first field is at `start`.
    fn descriptions(&self, start: usize) -> TokenStream {
        let locals = &self.locals;
        let steps = self.members.iter().zip(&self.types).zip(locals).map(|((member, ty), local)| {
            let name = match member {
                Member::Named(name) => name.unraw().to_string(),
                Member::Unnamed(index) => index.index.to_string(),
            };
            let (size, desc) = (constant(ty, "SIZE"), constant(ty, "DESC"));
            quote! {
                let #local = ::base::schema::FieldDesc { name: #name, offset: __at, ty: #desc };
                let __at = __at + #size;
            }
        });
        quote!(&{ let __at = #start; #(#steps)* let _ = __at; [#(#locals),*] })
    }

    /// Writes the locals to the front of `__out` and leaves `__out` at what follows.
    fn write(&self) -> TokenStream {
        let steps = self.types.iter().zip(&self.locals).map(|(ty, local)| {
            let size = constant(ty, "SIZE");
            quote! {
                let (__head, __out) = __out.split_at_mut(#size);
                <#ty as ::base::schema::Record>::write(#local, __head);
            }
        });
        quote!(#(#steps)*)
    }

    /// Reads the locals from the front of `__bytes`.
    fn read(&self) -> TokenStream {
        let steps = self.types.iter().zip(&self.locals).map(|(ty, local)| {
            let size = constant(ty, "SIZE");
            quote! {
                let (__head, __bytes) = __bytes.split_at(#size);
                let #local = <#ty as ::base::schema::Record>::read(__head)?;
            }
        });
        quote!(#(#steps)* let _ = __bytes;)
    }
}

/// `<ty as Record>::name`.
fn constant(ty: &Type, name: &str) -> TokenStream {
    let name = format_ident!("{name}");
    quote!(<#ty as ::base::schema::Record>::#name)
}

fn derive(mut input: DeriveInput) -> Result<TokenStream> {
    reject_attributes(&input.attrs)?;
    let Parts { size, memory, kind, write, read } = match &input.data {
        Data::Struct(data) => structure(&data.fields)?,
        Data::Enum(data) => enumeration(&input.ident, data.variants.iter())?,
        Data::Union(data) => {
            let message = "Record: a union has no single encoding; use a struct or an enum";
            return Err(Error::new(data.union_token.span, message));
        }
    };
    for param in input.generics.type_params_mut() {
        param.bounds.push(syn::parse_quote!(::base::schema::Record));
    }
    let (impl_generics, type_generics, where_clause) = input.generics.split_for_impl();
    let ident = &input.ident;
    let name = ident.unraw().to_string();
    Ok(quote! {
        #[automatically_derived]
        impl #impl_generics ::base::schema::Record for #ident #type_generics #where_clause {
            const SIZE: usize = #size;
            const DESC: &'static ::base::schema::TypeDesc = &::base::schema::TypeDesc {
                name: #name,
                size: <Self as ::base::schema::Record>::SIZE,
                kind: #kind,
            };
            const MEM: u64 = {
                let mut __hash = ::base::hash::Fnv::new();
                __hash.write(&::base::schema::mem_of::<Self>().to_le_bytes());
                #memory
                __hash.finish()
            };
            #[inline]
            fn write(&self, __out: &mut [u8]) {
                ::core::assert_eq!(__out.len(), <Self as ::base::schema::Record>::SIZE);
                #write
            }
            #[inline]
            fn read(__bytes: &[u8]) -> ::core::option::Option<Self> {
                if __bytes.len() != <Self as ::base::schema::Record>::SIZE {
                    return ::core::option::Option::None;
                }
                #read
            }
        }
    })
}

/// What differs between a struct and an enum.
struct Parts {
    size: TokenStream,
    memory: TokenStream,
    kind: TokenStream,
    /// The bodies of the two functions.
    write: TokenStream,
    read: TokenStream,
}

fn structure(fields: &Fields) -> Result<Parts> {
    let payload = Payload::new(fields)?;
    let (descriptions, braces) = (payload.descriptions(0), payload.braces(&quote!(Self)));
    let (write, read) = (payload.write(), payload.read());
    Ok(Parts {
        size: payload.size(),
        memory: payload.memory(),
        kind: quote!(::base::schema::Kind::Struct(#descriptions)),
        write: quote!(let #braces = self; #write let _ = __out;),
        read: quote!(#read ::core::option::Option::Some(#braces)),
    })
}

fn enumeration<'a>(name: &Ident, variants: impl ExactSizeIterator<Item = &'a Variant>) -> Result<Parts> {
    if variants.len() == 0 {
        return Err(Error::new(name.span(), "Record: an enum without variants has no values to encode"));
    }
    if variants.len() > 256 {
        let message = format!("Record: {} variants do not fit the u8 tag (at most 256)", variants.len());
        return Err(Error::new(name.span(), message));
    }
    let (mut sizes, mut memory) = (vec![], TokenStream::new());
    let (mut kinds, mut writes, mut reads) = (vec![], vec![], vec![]);
    let mut next_tag = 0;
    for variant in variants {
        reject_attributes(&variant.attrs)?;
        let tag = tag(variant, next_tag)?;
        next_tag = tag as u32 + 1;

        let payload = Payload::new(&variant.fields)?;
        let ident = &variant.ident;
        let name = ident.unraw().to_string();
        let (descriptions, braces) = (payload.descriptions(1), payload.braces(&quote!(Self::#ident)));
        let (write, read) = (payload.write(), payload.read());
        sizes.push(payload.size());
        memory.extend(payload.memory());
        kinds.push(quote!(::base::schema::VariantDesc { name: #name, tag: #tag, fields: #descriptions }));
        writes.push(quote!(#braces => { __tag.copy_from_slice(&[#tag]); #write __out.fill(0); }));
        reads.push(quote!(#tag => { #read ::core::option::Option::Some(#braces) }));
    }
    Ok(Parts {
        size: quote!({
            let mut __max = 0usize;
            #(if #sizes > __max { __max = #sizes; })*
            1 + __max
        }),
        memory,
        kind: quote!(::base::schema::Kind::Enum(&[#(#kinds),*])),
        write: quote!(let (__tag, __out) = __out.split_at_mut(1); match self { #(#writes)* }),
        read: quote! {
            let (__tag, __bytes) = __bytes.split_first()?;
            match *__tag { #(#reads)* _ => ::core::option::Option::None }
        },
    })
}

/// The variant's discriminant. Rust itself rejects two variants with the same one.
fn tag(variant: &Variant, next: u32) -> Result<u8> {
    let Some((_, value)) = &variant.discriminant else {
        return u8::try_from(next)
            .map_err(|_| Error::new(variant.span(), format!("Record: tag {next} does not fit in a u8")));
    };
    if let Expr::Lit(ExprLit { lit: Lit::Int(literal), .. }) = value
        && let Ok(tag) = literal.base10_parse::<u8>()
    {
        return Ok(tag);
    }
    Err(Error::new(value.span(), "Record: a discriminant must be an integer literal from 0 to 255"))
}

/// The derive has no options; an ignored `#[record(...)]` would look like it does something.
fn reject_attributes(attributes: &[Attribute]) -> Result<()> {
    match attributes.iter().find(|attribute| attribute.path().is_ident("record")) {
        Some(attribute) => Err(Error::new(attribute.span(), "Record: the derive takes no attributes")),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn error(input: TokenStream) -> String {
        let output = expand(input).to_string();
        assert!(output.contains("compile_error"), "accepted: {output}");
        output
    }

    #[test]
    fn unsupported_input_is_explained() {
        assert!(error(quote!(union U { a: u8, b: i8 })).contains("a union has no single encoding"));
        assert!(
            error(quote!(
                enum E {}
            ))
            .contains("without variants")
        );
        assert!(
            error(quote!(
                enum E {
                    A = 256,
                }
            ))
            .contains("0 to 255")
        );
        assert!(
            error(quote!(
                enum E {
                    A = -1,
                }
            ))
            .contains("0 to 255")
        );
        assert!(
            error(quote!(
                enum E {
                    A = X,
                }
            ))
            .contains("0 to 255")
        );
        assert!(
            error(quote!(
                enum E {
                    A = 255,
                    B,
                }
            ))
            .contains("tag 256 does not fit")
        );
        assert!(
            error(quote!(
                struct S {
                    #[record(skip)]
                    a: u8,
                }
            ))
            .contains("takes no attributes")
        );
    }

    #[test]
    fn the_tag_limits_the_variant_count() {
        let variants = |count: usize| (0..count).map(|index| format_ident!("V{index}")).collect::<Vec<_>>();
        let (fits, too_many) = (variants(256), variants(257));
        assert!(!expand(quote!(enum E { #(#fits),* })).to_string().contains("compile_error"));
        assert!(error(quote!(enum E { #(#too_many),* })).contains("257 variants"));
    }
}
