//! Web pages as sources of picture and sound, for days and unattended (vstack#198): what is loaded, what
//! is shown and heard, and when it is tried again. It comes from vswitcher's `vs-pages` and is made for
//! vswitcher and streamer.
//!
//! [`Pages`] decides and knows nothing about the browser, so it is tested without one. The browser is in
//! the crate `web-chromium`: it does what `Pages` says and gives the pictures to the application's
//! [`Wall`].
//!
//! `web-chromium` is a crate of its own, in `chromium/` and outside of vstack's workspace, because
//! building it downloads Chromium.

mod page;
mod pages;
pub mod server;
mod stuck;
mod trial;
mod view;
mod wall;

pub use page::{Order, Tab, Wanted};
pub use pages::Pages;
pub use stuck::Stuck;
pub use trial::Trial;
pub use view::{View, ZOOM};
pub use wall::{CardPicture, Shot, Size, Wall};
