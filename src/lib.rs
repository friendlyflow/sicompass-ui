//! sicompass-ui — the list renderer.
//!
//! Everything that turns an FFON tree into pixels and into an AccessKit tree:
//! the SDL3 window, the Vulkan device, font rasterisation, the list layout, the
//! key handlers, the insert-mode text field, and the screen-reader bridge.
//!
//! It knows about [`sicompass_sdk::Provider`] and nothing else. It does not
//! know that `settings.json` exists, that there is an updater, or that plugins
//! can be loaded — those belong to whoever embeds it, and are reached through
//! [`HostHooks`].
//!
//! Three embedders today: the `sicompass` application, the `loginsicompass`
//! greeter, and desicompass-superkey, which turns on
//! [`AppRenderer::launcher_mode`].
//!
//! # The boundary, as a rule
//!
//! Nothing here may depend on `sicompass-builtins`, `sicompass-updater`,
//! `wasmtime` or `reqwest`, and nothing here may import a `lib_*` provider
//! crate. Those are what a login screen must not have to link. When the
//! renderer needs an answer only the embedder has, it asks through
//! [`HostHooks`].

#![allow(dead_code, unused_imports)]

pub mod app_state;
pub mod render;
pub mod view;

pub mod accessibility;
pub mod accesskit_sdl;
pub mod boxes;
pub mod buffers;
pub mod canvas;
pub mod caret;
pub mod checkmark;
pub mod color;
pub mod events;
pub mod file_jobs;
pub mod fonts;
pub mod handlers;
pub mod help_text;
pub mod http;
pub mod icon;
pub mod image;
pub mod in_element;
pub mod layout;
pub mod list;
pub mod live_search;
pub mod meta;
pub mod motion;
pub mod pointer;
pub mod provider;
pub mod rectangle;
pub mod registry;
pub mod scroll_fill;
pub mod session_mode;
pub mod shaders;
pub mod shortcuts;
pub mod sound;
pub mod state;
pub mod style;
pub mod text;
pub mod trash;
pub mod typing_echo;
pub mod unicode_search;
pub mod video;
pub mod visual;

#[cfg(test)]
mod buffers_tests;
#[cfg(test)]
mod canvas_tests;
#[cfg(test)]
mod cursor_row_tests;
#[cfg(test)]
mod goto_tests;
#[cfg(test)]
mod launcher_mode_tests;
#[cfg(test)]
mod limits_tests;
#[cfg(test)]
mod meta_tests;
#[cfg(test)]
mod pointer_tests;
#[cfg(test)]
mod search_line_tests;
#[cfg(test)]
mod single_page_tests;
#[cfg(test)]
mod trash_tests;
#[cfg(test)]
mod visual_tests;

pub use app_state::{AppConfig, AppRenderer, AppState, ManualText, SiError};
pub use registry::{HostHooks, NoHooks, SettingsQueue, register_provider};
