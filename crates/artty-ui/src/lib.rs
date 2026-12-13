//! What artty's apps (artty, artty-code) draw alike: agents' messages as
//! markdown ([`markdown`]), and code's colors ([`highlight`]).

#[cfg(target_os = "macos")]
pub mod highlight;
#[cfg(target_os = "macos")]
pub mod markdown;
