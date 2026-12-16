#![warn(clippy::undocumented_unsafe_blocks)]

// The gpui-kit facade re-exports GPUI verbatim (`pub use ::gpui::*`), and the
// gpui-kit docs sanction aliasing the kit as `gpui` so existing `gpui::` paths
// keep resolving. This is a crate alias, not a glob import.
extern crate gpui_kit as gpui;

// Modules are crate-private so rustc reports dead code. Only `brand_icon` and
// `ocr` stay public because `examples/gen_icon.rs` and `examples/ocr_check.rs`
// use them; the root re-exports below are the intended external surface.
pub(crate) mod app;
pub(crate) mod barcode;
pub(crate) mod black;
pub mod brand_icon;
pub(crate) mod capture;
pub(crate) mod capture_cadence;
pub(crate) mod codec;
pub(crate) mod collage;
pub(crate) mod collage_window;
pub(crate) mod colorpicker;
pub(crate) mod config;
pub(crate) mod drag;
pub(crate) mod dragexport;
pub(crate) mod error;
pub(crate) mod exclusive;
pub(crate) mod geom;
pub(crate) mod gpu_lifecycle;
pub(crate) mod gpui_bridge;
pub(crate) mod hdr;
pub(crate) mod history;
pub(crate) mod history_window;
pub(crate) mod hotkey;
pub(crate) mod hoverpreview;
pub(crate) mod image_budget;
pub(crate) mod imagesplit;
pub(crate) mod imagesplit_window;
pub(crate) mod local_mt;
pub(crate) mod longcapture;
pub(crate) mod longpreview;
pub(crate) mod longtrim;
pub(crate) mod longworker;
pub(crate) mod markdown_api;
mod migrate;
pub(crate) mod net;
pub mod ocr;
pub(crate) mod orb_stitcher;
pub(crate) mod overlay;
pub(crate) mod perf;
pub(crate) mod pin;
pub(crate) mod pin_card;
pub(crate) mod pin_edit;
pub(crate) mod pin_snap;
pub(crate) mod platform;
pub(crate) mod recognition_window;
pub(crate) mod record;
pub(crate) mod scroll_step;
pub(crate) mod selection_translate;
pub(crate) mod settings;
pub(crate) mod sidecar;
pub(crate) mod smart_selection;
pub(crate) mod table;
pub(crate) mod table_api;
pub(crate) mod table_window;
pub(crate) mod translate;
pub(crate) mod uia;
pub(crate) mod update;
mod vision;

pub use app::{once_capture, run};
pub use error::{Error, Result};

/// Product name shown to users (window titles, brand, about page, installer).
/// 历史路径使用固定的 `FastPin` 目录名，而不是从本常量拼出来；`migrate` moves
/// the data a pre-rebrand build left behind on first start. Every internal identifier —
/// crate name, window classes, `WM_FASTPIN_*` messages, the settings text-input
/// element id and the GitHub repository — now uses the FastPin name too.
pub const APP_NAME: &str = "FastPin";
