//! `#[derive(Config)]`.
//!
//! For a struct it generates `Default` and `config::Config`; for a fieldless enum only the
//! trait. The field expressions are passed through untouched, so rustc type-checks them and
//! reports errors at the user's own code. The generated code holds no statics.

use proc_macro2::{TokenStream, TokenTree};
use quote::{quote, quote_spanned};
use syn::ext::IdentExt;
use syn::meta::ParseNestedMeta;
use syn::parse::ParseStream;
use syn::spanned::Spanned;
use syn::{
    AngleBracketedGenericArguments, Attribute, Data, DataEnum, DeriveInput, Error, Expr, ExprLit, Field,
    Fields, Ident, Lit, LitStr, Meta, Result, Token,
};

pub(crate) fn expand(input: TokenStream) -> TokenStream {
    syn::parse2(input).and_then(derive).unwrap_or_else(Error::into_compile_error)
}

fn derive(input: DeriveInput) -> Result<TokenStream> {
    if !input.generics.params.is_empty() {
        return Err(Error::new(input.generics.span(), "Config: a config type cannot be generic"));
    }
    reject_attrs(&input.attrs, "a type")?;
    match &input.data {
        Data::Struct(data) => match &data.fields {
            Fields::Named(fields) => derive_struct(&input.ident, &fields.named.iter().collect::<Vec<_>>()),
            _ => Err(Error::new(input.ident.span(), "Config: the struct needs named fields")),
        },
        Data::Enum(data) => derive_enum(&input.ident, data),
        Data::Union(_) => Err(Error::new(input.ident.span(), "Config: unions are not supported")),
    }
}

fn derive_enum(ident: &Ident, data: &DataEnum) -> Result<TokenStream> {
    let mut variants = vec![];
    for variant in &data.variants {
        if !matches!(variant.fields, Fields::Unit) {
            let message = "Config: an enum value cannot have variants with fields";
            return Err(Error::new(variant.span(), message));
        }
        reject_attrs(&variant.attrs, "a variant")?;
        variants.push(&variant.ident);
    }
    if variants.is_empty() {
        return Err(Error::new(ident.span(), "Config: the enum has no variants"));
    }
    let names: Vec<String> = variants.iter().map(|v| v.unraw().to_string()).collect();
    Ok(quote! {
        #[automatically_derived]
        impl ::config::Config for #ident {
            type Scalar = ::config::NoRange;
            fn kind() -> ::config::Kind {
                ::config::enum_kind(&[#(#names),*])
            }
            fn load(&mut self, item: &::config::toml::Item, loader: &mut ::config::Loader<'_>) {
                loader.variant(item, self, &[#((#names, Self::#variants)),*]);
            }
            fn to_toml(&self) -> ::config::toml::Value {
                ::config::toml::Value::from(match self { #(Self::#variants => #names),* })
            }
        }
    })
}

fn derive_struct(ident: &Ident, fields: &[&Field]) -> Result<TokenStream> {
    let (mut defaults, mut checks, mut loads) = (vec![], vec![], vec![]);
    let (mut saves, mut holds, mut describes, mut names) = (vec![], vec![], vec![], vec![]);
    for field in fields {
        let id = field.ident.as_ref().expect("the caller passes named fields");
        let ty = &field.ty;
        let name = id.unraw().to_string();
        let attrs = FieldAttrs::parse(field)?;

        // Whether a type is a value or a group is known to rustc and not to this macro, so
        // these rules are constant assertions in the generated code.
        let is_group = quote!(<#ty as ::config::Config>::GROUP);
        if attrs.default.is_none() {
            let message = format!(
                "Config: `{name}` is a value, so it needs a doc comment and `#[config(default = ...)]`"
            );
            checks.push(quote_spanned!(ty.span()=> const _: () = ::core::assert!(#is_group, #message);));
        } else if attrs.has_metadata() {
            let message = format!("Config: `{name}` is a group, which takes no attribute but `default`");
            checks.push(quote_spanned!(ty.span()=> const _: () = ::core::assert!(!#is_group, #message);));
        }

        let FieldAttrs { doc, default, unit, range, step, user, restart } = attrs;
        let default = default.unwrap_or_else(|| quote!(::core::default::Default::default()));
        let unit = unit.unwrap_or_default();
        let range = option(range);
        let step = option(step);
        let restart_class = match restart {
            None => quote!(Live),
            Some(Restart::Module) => quote!(Module),
            Some(Restart::Process) => quote!(Process),
        };
        defaults.push(quote!(#id: #default));
        loads.push(quote!(loader.field(item, #name, &mut self.#id, #range);));
        saves.push(quote!((#name, ::config::Config::to_toml(&self.#id))));
        holds.push(match restart {
            None => quote!(::config::Config::hold_restart(&mut self.#id, &startup.#id);),
            Some(_) => quote!(::core::clone::Clone::clone_from(&mut self.#id, &startup.#id);),
        });
        describes.push(quote! {
            ::config::describe(&self.#id, path, #name, ::config::Meta {
                doc: #doc, unit: #unit, range: #range, step: #step, user: #user,
                restart: ::config::Restart::#restart_class,
            }, out);
        });
        names.push(name);
    }
    Ok(quote! {
        #(#checks)*
        #[automatically_derived]
        impl ::core::default::Default for #ident {
            fn default() -> Self {
                Self { #(#defaults),* }
            }
        }
        #[automatically_derived]
        impl ::config::Config for #ident {
            type Scalar = ::config::NoRange;
            const GROUP: bool = true;
            fn kind() -> ::config::Kind {
                ::config::struct_kind::<Self>()
            }
            fn load(&mut self, item: &::config::toml::Item, loader: &mut ::config::Loader<'_>) {
                if loader.table(item, &[#(#names),*]) {
                    #(#loads)*
                }
            }
            fn to_toml(&self) -> ::config::toml::Value {
                ::config::inline_table([#(#saves),*])
            }
            fn hold_restart(&mut self, startup: &Self) {
                #(#holds)*
            }
            fn describe(&self, path: &str, out: &mut ::std::vec::Vec<::config::Entry>) {
                #(#describes)*
            }
        }
    })
}

enum Restart {
    Module,
    Process,
}

#[derive(Default)]
struct FieldAttrs {
    doc: String,
    default: Option<TokenStream>,
    unit: Option<String>,
    range: Option<TokenStream>,
    step: Option<TokenStream>,
    user: bool,
    restart: Option<Restart>,
}

impl FieldAttrs {
    fn parse(field: &Field) -> Result<Self> {
        let mut out = Self::default();
        let mut tagged = None;
        for attr in &field.attrs {
            if let Meta::NameValue(meta) = &attr.meta
                && meta.path.is_ident("doc")
                && let Expr::Lit(ExprLit { lit: Lit::Str(line), .. }) = &meta.value
            {
                let line = line.value();
                if !out.doc.is_empty() && !line.trim().is_empty() {
                    out.doc.push(' ');
                }
                out.doc.push_str(line.trim());
            } else if attr.path().is_ident("config") {
                tagged = Some(attr);
                attr.parse_nested_meta(|meta| out.parse_item(&meta))?;
            }
        }
        if let Some(attr) = tagged {
            let name = field.ident.as_ref().map(Ident::to_string).unwrap_or_default();
            if out.default.is_none() {
                let message = format!("Config: `{name}` needs `default = ...`");
                return Err(Error::new(attr.span(), message));
            }
            if out.doc.is_empty() {
                let message =
                    format!("Config: `{name}` needs a doc comment, which is its description in the editor");
                return Err(Error::new(field.span(), message));
            }
        }
        Ok(out)
    }

    fn parse_item(&mut self, meta: &ParseNestedMeta<'_>) -> Result<()> {
        let key = meta.path.get_ident().map(Ident::to_string).unwrap_or_default();
        let twice = match key.as_str() {
            "default" => self.default.replace(expression(meta.value()?)?).is_some(),
            "unit" => self.unit.replace(meta.value()?.parse::<LitStr>()?.value()).is_some(),
            "range" => {
                let range = expression(meta.value()?)?;
                if is_inverted(&range) {
                    return Err(meta.error("Config: the start of the range is above its end"));
                }
                self.range.replace(range).is_some()
            }
            "step" => {
                let step = expression(meta.value()?)?;
                if literal(step.clone()).is_some_and(|step| step <= 0.0) {
                    return Err(meta.error("Config: a step has to be above zero"));
                }
                self.step.replace(step).is_some()
            }
            "user" => std::mem::replace(&mut self.user, true),
            "restart" => {
                let class: LitStr = meta.value()?.parse()?;
                let restart = match class.value().as_str() {
                    "module" => Restart::Module,
                    "process" => Restart::Process,
                    _ => {
                        let message = "Config: expected \"module\" or \"process\"";
                        return Err(Error::new(class.span(), message));
                    }
                };
                self.restart.replace(restart).is_some()
            }
            _ => {
                return Err(
                    meta.error("Config: expected `default`, `unit`, `range`, `step`, `user` or `restart`")
                );
            }
        };
        if twice { Err(meta.error(format!("Config: `{key}` is given twice"))) } else { Ok(()) }
    }

    fn has_metadata(&self) -> bool {
        self.unit.is_some()
            || self.range.is_some()
            || self.step.is_some()
            || self.user
            || self.restart.is_some()
    }
}

fn option(tokens: Option<TokenStream>) -> TokenStream {
    match tokens {
        Some(tokens) => quote!(::core::option::Option::Some(#tokens)),
        None => quote!(::core::option::Option::None),
    }
}

/// The tokens up to the next comma. `syn` without `full` cannot parse every expression, and
/// need not: rustc does. A comma between angle brackets is recognised in a turbofish only, so
/// `<FixedVec<f32, 4>>::new()` has to be written `FixedVec::<f32, 4>::new()`.
fn expression(input: ParseStream<'_>) -> Result<TokenStream> {
    let mut out = TokenStream::new();
    while !input.is_empty() && !input.peek(Token![,]) {
        // syn counts the two colons as two tokens.
        if input.peek(Token![::]) && input.peek3(Token![<]) {
            let arguments: AngleBracketedGenericArguments = input.parse()?;
            out.extend(quote!(#arguments));
        } else {
            out.extend([input.parse::<TokenTree>()?]);
        }
    }
    if out.is_empty() { Err(input.error("Config: expected an expression")) } else { Ok(out) }
}

/// The value of a number literal. Anything else, such as a constant or a `Duration`, is not
/// known here; a range that rejects its default is then reported when the store opens.
fn literal(tokens: TokenStream) -> Option<f64> {
    match syn::parse2(tokens).ok()? {
        Lit::Int(number) => number.base10_digits().parse().ok(),
        Lit::Float(number) => number.base10_digits().parse().ok(),
        _ => None,
    }
}

fn is_inverted(range: &TokenStream) -> bool {
    let tokens: Vec<TokenTree> = range.clone().into_iter().collect();
    let is = |token: &TokenTree, c| matches!(token, TokenTree::Punct(punct) if punct.as_char() == c);
    let operator = tokens.windows(3).position(|t| is(&t[0], '.') && is(&t[1], '.') && is(&t[2], '='));
    let end = |tokens: &[TokenTree]| literal(tokens.iter().cloned().collect());
    operator.is_some_and(|i| match (end(&tokens[..i]), end(&tokens[i + 3..])) {
        (Some(lo), Some(hi)) => lo > hi,
        _ => false,
    })
}

/// `#[config(...)]` belongs on fields; anywhere else it would be silently ignored.
fn reject_attrs(attrs: &[Attribute], place: &str) -> Result<()> {
    match attrs.iter().find(|attr| attr.path().is_ident("config")) {
        Some(attr) => {
            Err(Error::new(attr.span(), format!("Config: `#[config(...)]` does nothing on {place}")))
        }
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use syn::parse_quote;

    use super::*;

    /// The error message of a derive that must fail.
    fn error(input: DeriveInput) -> String {
        derive(input).map(|tokens| tokens.to_string()).unwrap_err().to_string()
    }

    #[test]
    fn bad_input_is_explained() {
        let cases: [(DeriveInput, &str); 18] = [
            (
                parse_quote!(
                    struct A {
                        #[config(default = 1.0)]
                        x: f32,
                    }
                ),
                "`x` needs a doc comment",
            ),
            (
                parse_quote!(
                    struct A {
                        #[doc = "  "]
                        #[config(default = 1.0)]
                        x: f32,
                    }
                ),
                "`x` needs a doc comment",
            ),
            (
                parse_quote!(
                    struct A {
                        #[doc = "d"]
                        #[config(user)]
                        x: f32,
                    }
                ),
                "needs `default = ...`",
            ),
            (
                parse_quote!(
                    struct A {
                        #[config(defualt = 1.0)]
                        x: f32,
                    }
                ),
                "expected `default`, `unit`",
            ),
            (
                parse_quote!(
                    struct A {
                        #[config(default = 1, default = 2)]
                        x: i32,
                    }
                ),
                "given twice",
            ),
            (
                parse_quote!(
                    struct A {
                        #[config(user, user)]
                        x: i32,
                    }
                ),
                "given twice",
            ),
            (
                parse_quote!(
                    struct A {
                        #[config(restart = "never")]
                        x: i32,
                    }
                ),
                "\"module\" or \"process\"",
            ),
            (
                parse_quote!(
                    struct A {
                        #[config(default = , user)]
                        x: i32,
                    }
                ),
                "expected an expression",
            ),
            (
                parse_quote!(
                    struct A {
                        #[config(default = 1.0, range = 2.0..=-1.5)]
                        x: f32,
                    }
                ),
                "above its end",
            ),
            (
                parse_quote!(
                    struct A {
                        #[config(default = 1, step = 0)]
                        x: i32,
                    }
                ),
                "above zero",
            ),
            (
                parse_quote!(
                    struct A {
                        #[config(default = 1.0, step = -0.5)]
                        x: f32,
                    }
                ),
                "above zero",
            ),
            (
                parse_quote!(
                    struct A(f32);
                ),
                "named fields",
            ),
            (
                parse_quote!(
                    struct A<T> {
                        x: T,
                    }
                ),
                "cannot be generic",
            ),
            (
                parse_quote!(
                    #[config(user)]
                    struct A {
                        x: B,
                    }
                ),
                "does nothing on a type",
            ),
            (
                parse_quote!(
                    enum A {
                        X(i32),
                    }
                ),
                "variants with fields",
            ),
            (
                parse_quote!(
                    enum A {
                        #[config(user)]
                        X,
                    }
                ),
                "does nothing on a variant",
            ),
            (
                parse_quote!(
                    enum A {}
                ),
                "no variants",
            ),
            (parse_quote!(union A { x: i32 }), "unions"),
        ];
        for (input, expected) in cases {
            let message = error(input);
            assert!(message.contains(expected), "{message:?} does not mention {expected:?}");
        }
    }

    #[test]
    fn a_comma_inside_a_turbofish_does_not_end_the_expression() {
        let field: Field = parse_quote! {
            #[doc = " One"]
            #[doc = " two"]
            #[config(default = FixedVec::<f32, 4>::new(), unit = "mm", user)]
            x: FixedVec<f32, 4>
        };
        let attrs = FieldAttrs::parse(&field).unwrap();
        assert_eq!(attrs.default.unwrap().to_string(), quote!(FixedVec::<f32, 4>::new()).to_string());
        assert_eq!((attrs.doc.as_str(), attrs.unit.as_deref(), attrs.user), ("One two", Some("mm"), true));
    }
}
