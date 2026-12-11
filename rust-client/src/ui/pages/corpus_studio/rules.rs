//! Preserves existing incoming graph edges when saving edited terms so
//! pre-existing databases remain 100% backward compatible.
use super::*;

pub(super) fn incoming(snapshot: &GraphSnapshot, id: &str) -> Vec<GraphEdge> {
    snapshot
        .edges
        .iter()
        .filter(|edge| edge.target_id == id)
        .cloned()
        .collect()
}
