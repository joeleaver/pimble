//! Packing items into rows so that no two overlap at a zoom.

use std::collections::HashMap;

use pimble_plugin_sdk::prelude::Addr;

use super::{Item, View};

/// How wide a label is drawn, roughly, in pixels: enough to pack rows by.
pub fn label_px(label: &str) -> f64 {
    16.0 + 7.2 * label.chars().count() as f64
}

/// Each item's row within its lane, packed first-fit in order of start so no
/// two overlap at `view` (a point or a narrow bar takes its label's width),
/// and how many rows each lane (`None`: the items in no lane) needs.
pub fn pack(items: &[Item], view: View) -> (HashMap<Addr, usize>, HashMap<Option<Addr>, usize>) {
    let mut order: Vec<&Item> = items.iter().collect();
    order.sort_by_key(|i| i.start);
    let mut ends: HashMap<Option<Addr>, Vec<f64>> = HashMap::new();
    let mut rows = HashMap::new();
    for item in order {
        let x0 = view.x(item.start);
        let bar = item.end.map_or(0.0, |e| view.x(e) - x0);
        let x1 = x0 + bar.max(label_px(&item.label) + 12.0);
        let lane = ends.entry(item.lane).or_default();
        let row = match lane.iter().position(|end| *end + 6.0 <= x0) {
            Some(r) => r,
            None => {
                lane.push(f64::NEG_INFINITY);
                lane.len() - 1
            }
        };
        lane[row] = x1;
        rows.insert(item.addr, row);
    }
    let counts = ends.into_iter().map(|(lane, rows)| (lane, rows.len())).collect();
    (rows, counts)
}
