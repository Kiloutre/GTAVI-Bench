// SPDX-License-Identifier: GPL-3.0-or-later
//! GTAVI-Bench core: the platform-independent part of the benchmark harness, ported from the Python
//! implementation (`gtavi_bench/`). Definitions, settings and their mapping to layer profiles,
//! detection scoring, frame-log parsing and statistics, the ready detector, the shader-cache
//! classifier, report building/validation, Markdown summaries and comparisons.
//! See `docs/port/port-core.md` for the API overview.

pub mod builds;
pub mod campath;
pub mod crash;
pub mod canvas;
pub mod countdown;
pub mod card;
pub mod defs;
pub mod detect;
pub mod framelogs;
pub mod imagecheck;
pub mod htmlreport;
pub mod graphs;
pub mod layerid;
pub mod layers;
pub mod mosaic;
pub mod nav;
pub mod picture;
pub mod pmlog;
pub mod playseed;
pub mod presents;
pub mod presets;
pub mod portwatch;
pub mod portdirs;
pub mod prewarm;
pub mod preloadcap;
pub mod profset;
pub mod pyfmt;
pub mod ready;
pub mod relaunch;
pub mod title;
pub mod report;
pub mod resample;
pub mod retention;
pub mod runfolder;
pub mod segcols;
pub mod score;
pub mod shadercache;
pub mod shadertotals;
pub mod stats;
pub mod status;
pub mod stream;
pub mod summarize;
pub mod warmprog;
pub mod warmskip;
pub mod loadstats;
pub mod warmstats;

pub use defs::{Loaded, Source, TimelineEntry};
pub use detect::{Clues, Detection, Support};
pub use layers::{LaunchPlan, Mapping, Profile, Resolved};
pub use report::{BuildOptions, Report};
pub use stats::{FrameStats, SummaryLine};
