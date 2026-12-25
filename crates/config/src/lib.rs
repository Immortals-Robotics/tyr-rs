//! Configuration: a tagged field in a plain struct, layered TOML files, live edits.
//!
//! ```
//! use base::Duration;
//! use config::Config;
//!
//! #[derive(Config, Clone, Copy)]
//! pub struct GoalieCfg {
//!     /// Depth of the notch in the goalie box
//!     #[config(default = 600.0, unit = "mm", range = 0.0..=2000.0, step = 10.0)]
//!     pub box_notch: f32,
//!     /// How long the ball must be clear before the goalie stops clearing
//!     #[config(default = Duration::from_millis(300), user)]
//!     pub clear_hysteresis: Duration,
//! }
//!
//! /// The TOML table of `goalie` is `[goalie]`.
//! #[derive(Config, Clone, Copy)]
//! pub struct SoccerCfg {
//!     pub goalie: GoalieCfg,
//! }
//!
//! let (cfg, problems) = config::from_text::<SoccerCfg>("goalie.box_notch = 900");
//! assert!(problems.is_empty());
//! assert_eq!(cfg.goalie.box_notch, 900.0);
//! ```
//!
//! # The derive
//!
//! A field with `#[config(...)]` is a **value**: it needs a doc comment and a `default`. A
//! field without it is a **group**, another struct that derives `Config`, and becomes a
//! nested table. A group field may take `default` alone (with a doc comment), so that one
//! struct can be used several times with different defaults. The derive also implements
//! `Default`.
//!
//! | Attribute | Meaning |
//! |---|---|
//! | `default = expr` | an expression of the field's type |
//! | `unit = "mm"` | for the editor |
//! | `range = lo..=hi` | in [`Config::Scalar`]; a value outside it is rejected. Applies to every number in an array or vector |
//! | `step = x` | for the editor, in [`Config::Scalar`] |
//! | `user` | saved to the per-machine file by default |
//! | `restart = "module"` or `"process"` | the value cannot change live: modules keep the one from startup, see [`Store::running`] |
//!
//! In an array of structs, `restart` counts on the array and not on the fields of the struct.
//!
//! A range that is upside down or a step of zero does not compile when it is written in
//! numbers. A value without a doc comment does not either:
//!
//! ```compile_fail
//! #[derive(config::Config, Clone)]
//! struct Undocumented {
//!     #[config(default = 1.0)]
//!     x: f32,
//! }
//! ```
//!
//! Nor does a value that is not tagged, a range of the wrong type, or metadata on a group:
//!
//! ```compile_fail
//! #[derive(config::Config, Clone)]
//! struct Untagged {
//!     /// Documented, but with no default
//!     x: f32,
//! }
//! ```
//! ```compile_fail
//! #[derive(config::Config, Clone)]
//! struct WrongRange {
//!     /// A duration has a range of durations
//!     #[config(default = base::Duration::ZERO, range = 0.0..=1.0)]
//!     x: base::Duration,
//! }
//! ```
//! ```compile_fail
//! #[derive(config::Config, Clone)]
//! struct Inner {
//!     /// A value
//!     #[config(default = 1.0)]
//!     x: f32,
//! }
//! #[derive(config::Config, Clone)]
//! struct Outer {
//!     /// A group has no home file of its own
//!     #[config(default = Inner { x: 2.0 }, user)]
//!     inner: Inner,
//! }
//! ```
//!
//! # The runtime
//!
//! A [`Store`] belongs to one thread of the shell. It overlays the defaults with the project
//! file, the per-machine file and the live edits, and holds the result. Nothing is global, so
//! any number of stores can live in one process. Whenever it reports changes, the shell
//! publishes the parts the modules need through a [`Shared`] each. It takes them from
//! [`Store::running`], which holds back the changes that need a restart:
//!
//! ```no_run
//! # use config::{Config, Shared, Store};
//! # #[derive(Config, Clone, Copy)] struct SoccerCfg {}
//! # #[derive(Config, Clone)] struct Root { soccer: SoccerCfg }
//! let mut store = Store::<Root>::open("data/config.toml", "data/user.toml");
//! let shared = Shared::new(store.running().soccer);
//! // On the config thread, every 200 ms:
//! if store.poll().is_some_and(|changes| !changes.is_empty()) {
//!     shared.publish(store.running().soccer);
//! }
//! // On the module's thread, once at the start and then at each tick:
//! let mut snapshot = shared.snapshot();
//! shared.refresh(&mut snapshot);
//! ```

#![forbid(unsafe_code)]

mod edit;
mod schema;
mod shared;
mod store;
mod text;
mod value;

pub use macros::Config;
pub use schema::{Entry, Kind, Meta, Restart, describe, enum_kind, schema, struct_kind};
pub use shared::{Shared, Snapshot};
pub use store::{Change, SaveTo, Store, from_text, to_text};
pub use text::{RecordedChange, TextError, changes_toml, parse_changes, parse_schema, schema_toml};
pub use value::{Config, Loader, NoRange, Problem, ProblemKind, Scalar, Source, inline_table};

/// The two TOML types that appear in [`Config`], for the generated code.
pub mod toml {
    pub use toml_edit::{Item, Value};
}
