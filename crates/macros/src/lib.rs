//! Proc macros for the workspace. Each derive lives in its own file.
//!
//! This crate depends on none of ours. The code it generates names `::base` and `::config`
//! by absolute path, so a crate that uses a derive must depend on the crate it names.

use proc_macro::TokenStream;

mod config;
mod record;

/// Implements `base::schema::Record`: a fixed-size little-endian encoding and its
/// description. See `base::schema` for the format and `record.rs` for what is accepted.
#[proc_macro_derive(Record, attributes(record))]
pub fn derive_record(input: TokenStream) -> TokenStream {
    record::expand(input.into()).into()
}

/// Implements `config::Config` for a struct of tagged fields, or for a fieldless enum used as
/// a value. See the `config` crate for the attributes.
#[proc_macro_derive(Config, attributes(config))]
pub fn derive_config(input: TokenStream) -> TokenStream {
    config::expand(input.into()).into()
}
