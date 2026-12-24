//! The display-name pipeline lives in the `api` crate, so the server and the
//! admin tool share one implementation
//! ([`api::display_name`]; the rules are in
//! [4.2.5 *Display names*](../../../docs/4.2.5-authentication.md#display-names)).
//! Re-exported here so the server's code and tests name it as before.

pub use api::display_name::*;
