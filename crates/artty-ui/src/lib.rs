//! What artty draws apart from terminals: agents' messages as
//! markdown ([`markdown`]), and code's colors ([`highlight`]).

#[cfg(target_os = "macos")]
pub mod highlight;
#[cfg(target_os = "macos")]
pub mod markdown;
