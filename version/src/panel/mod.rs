//! Shared state panel.
//!
//! One [`Snapshot`] is gathered from real counters. [`layout`] turns that
//! snapshot into the lines and the query graph. The HDMI console and the
//! status page each have a thin renderer over that model, so the fields,
//! order, labels, and series are written once.
//!
//! The query graph is a fixed ring of [`BUCKETS`] buckets of [`BUCKET_SECS`]
//! seconds (five minutes). Client addresses sit in a fixed table of
//! [`CLIENT_CAP`] slots. The ranked list keeps [`TOP_N`]. Nothing here
//! allocates.

mod layout;
mod render;
mod ring;
mod snapshot;

pub use layout::{layout, Graph, Model, JSON_KEYS, LINES};
pub use render::{paint_graph, render_html, write_json, GRAPH_PX, HTML_CAP, JSON_CAP};
pub use ring::{
    kind_from_rcode, Fail, Kind, QueryBook, BOOK_LEN, BUCKETS, BUCKET_SECS, CLIENT_CAP, TOP_N,
    WINDOW_SECS,
};
pub use snapshot::{Snapshot, SNAP_LEN};
