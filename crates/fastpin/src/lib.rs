// The gpui-kit facade re-exports GPUI verbatim (`pub use ::gpui::*`), and the
// gpui-kit docs sanction aliasing the kit as `gpui` so existing `gpui::` paths
// keep resolving. This is a crate alias, not a glob import.
extern crate gpui_kit as gpui;

// Modules are public for the CLI entry point, examples and tests; the root
// re-exports below are the intended external surface.
pub mod app;
pub mod barcode;
pub mod black;
pub mod brand_icon;
pub mod capture;
pub mod capture_cadence;
pub mod codec;
pub mod collage;
pub mod collage_window;
pub mod colorpicker;
pub mod config;
pub mod drag;
pub mod dragexport;
pub mod error;
pub mod exclusive;
pub mod geom;
pub mod gpu_lifecycle;
pub mod gpui_bridge;
pub mod hdr;
pub mod history;
pub mod history_window;
pub mod hotkey;
pub mod hoverpreview;
pub mod image_budget;
pub mod imagesplit;
pub mod imagesplit_window;
pub mod latex_api;
pub mod latex_preview;
pub mod latex_window;
pub mod longcapture;
pub mod longpreview;
pub mod longtrim;
pub mod longworker;
pub mod markdown_api;
pub mod markdown_window;
mod migrate;
pub mod net;
pub mod ocr;
pub mod orb_stitcher;
pub mod overlay;
pub mod perf;
pub mod pin;
pub mod pin_edit;
pub mod pin_snap;
pub mod platform;
pub mod recognition_window;
pub mod scroll_step;
pub mod settings;
pub mod smart_selection;
pub mod table;
pub mod table_api;
pub mod table_window;
pub mod translate;
pub mod uia;
pub mod update;
mod vision;

pub use app::{once_capture, run};
pub use error::{Error, Result};

/// Product name shown to users (window titles, brand, about page, installer).
/// 历史路径使用固定的 `FastPin` 目录名，而不是从本常量拼出来；`migrate` moves
/// the data a pre-rebrand build left behind on first start. Every internal identifier —
/// crate name, window classes, `WM_FASTPIN_*` messages, the settings text-input
/// element id and the GitHub repository — now uses the FastPin name too.
pub const APP_NAME: &str = "FastPin";
