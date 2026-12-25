//! Soccer and nav as a dynamic library. A stack with the `hot-reload` feature plays with it as
//! soon as it is built; see [`hot`].

// The exported function.
#![allow(unsafe_code)]

hot::export!(hot::Soccer);
