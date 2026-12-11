//! The native desktop update state machine (S4.11): the persisted update record, its policy,
//! the installation-keyed runtime that checks, downloads, reserves, hands off to the helper,
//! installs and recovers, and the production native authority behind the desktop channel.
//!
//! TypeScript sources: `src/update/desktop/{service,store,policy,types,native-provider,
//! native-record,identity,bundle-identity}.ts`. Service adoption is in `adopt`.
#![allow(clippy::result_large_err)]

pub mod adopt;
pub mod authority;
pub mod deps;
pub mod helper;
pub mod installation;
pub mod machine;
pub mod native_tx;
pub mod ops;
pub mod policy;
pub mod record;

/// Grammar shared with the helper (`desktop-native` validates every pipe message with it).
pub mod validate {
    pub use pacer_desktop_native::validate::{
        MAX_SAFE_INTEGER as MAX_SAFE, hash, identifier, version,
    };
}

pub use deps::{Session, unavailable};
pub use machine::{Deps, Runtime};
pub use policy::Request;
