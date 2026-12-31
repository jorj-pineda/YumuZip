//! Keeps scrolling long lists fast while a screen reader, or any other app
//! that reads windows, is connected.
//!
//! egui gives every widget's place in window coordinates, so scrolling moves
//! all of them, and AccessKit then handles each as a changed widget: about
//! 15,000 for a playlist of 5,000 songs, on every frame. Here the scrolled
//! content carries the scroll offset once, and the widgets in it keep a place
//! relative to it, which scrolling leaves alone. AccessKit adds the two up, so
//! assistive tools still find every widget at the same place.

use std::collections::HashMap;

use eframe::egui::{self, accesskit};

/// Call first inside a `ScrollArea` with a long list. Does nothing unless an
/// assistive tool is connected.
pub fn moves_as_one(ui: &egui::Ui) {
    let origin = ui.max_rect().min.to_vec2();
    let marked = ui.ctx().accesskit_node_builder(ui.unique_id(), |node| {
        node.set_transform(offset(accesskit::Vec2::new(
            origin.x.into(),
            origin.y.into(),
        )));
    });
    if marked.is_some() {
        // Ignored when it is there already.
        ui.ctx().add_plugin(RelativePlaces);
    }
}

/// Makes the places of the widgets under each [`moves_as_one`] relative to it,
/// once a frame is drawn and its tree is complete.
struct RelativePlaces;

impl egui::Plugin for RelativePlaces {
    fn debug_name(&self) -> &'static str {
        "relative places"
    }

    fn output_hook(&mut self, _ctx: &egui::Context, output: &mut egui::FullOutput) {
        if let Some(update) = &mut output.platform_output.accesskit_update {
            make_relative(update);
        }
    }
}

fn make_relative(update: &mut accesskit::TreeUpdate) {
    let Some(root) = update.tree.as_ref().map(|tree| tree.root) else {
        return;
    };
    let moved = |(id, node): &(accesskit::NodeId, accesskit::Node)| {
        *id != root && node.transform().is_some()
    };
    if !update.nodes.iter().any(moved) {
        return;
    }
    let index: HashMap<_, _> = update
        .nodes
        .iter()
        .enumerate()
        .map(|(i, (id, _))| (*id, i))
        .collect();
    let mut waiting = vec![(root, accesskit::Vec2::ZERO)];
    while let Some((id, mut origin)) = waiting.pop() {
        let Some(&i) = index.get(&id) else {
            continue;
        };
        let node = &mut update.nodes[i].1;
        if let Some(bounds) = node.bounds() {
            node.set_bounds(bounds - origin);
        }
        // The root's own transform is the display scale, not an offset.
        if id != root
            && let Some(transform) = node.transform()
        {
            let [.., x, y] = transform.as_coeffs();
            let own = accesskit::Vec2::new(x, y);
            node.set_transform(offset(own - origin));
            origin = own;
        }
        waiting.extend(node.children().iter().map(|child| (*child, origin)));
    }
}

fn offset(by: accesskit::Vec2) -> accesskit::Affine {
    accesskit::Affine::translate(by)
}

/// `update` with every widget's bounds in window coordinates again, found the
/// way AccessKit finds them: each parent's transform is applied in turn.
#[cfg(test)]
pub fn in_window(mut update: accesskit::TreeUpdate) -> accesskit::TreeUpdate {
    let root = update.tree.as_ref().expect("a whole tree").root;
    let nodes: HashMap<_, _> = update.nodes.iter().cloned().collect();
    let parents: HashMap<_, _> = nodes
        .iter()
        .flat_map(|(id, node)| node.children().iter().map(move |child| (*child, *id)))
        .collect();
    for (id, node) in &mut update.nodes {
        let Some(mut bounds) = node.bounds() else {
            continue;
        };
        let mut at = *id;
        while let Some(parent) = parents.get(&at).filter(|parent| **parent != root) {
            if let Some(transform) = nodes[parent].transform() {
                bounds = transform.transform_rect_bbox(bounds);
            }
            at = *parent;
        }
        node.set_bounds(bounds);
    }
    update
}

#[cfg(test)]
mod tests {
    use super::*;
    use accesskit::{NodeId, Rect, TreeUpdate};

    /// One frame of a list of buttons scrolled down by `scroll`: its tree, and
    /// where egui put each button.
    fn draw(ctx: &egui::Context, scroll: f32) -> (TreeUpdate, Vec<(NodeId, egui::Rect)>) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(300.0, 200.0),
            )),
            ..Default::default()
        };
        let mut buttons = Vec::new();
        let mut output = ctx.run_ui(input, |ui| {
            ui.add_space(20.0);
            let above = ui.button("Above the list");
            buttons.push((above.id.accesskit_id(), above.rect));
            egui::ScrollArea::vertical()
                .vertical_scroll_offset(scroll)
                .show(ui, |ui| {
                    moves_as_one(ui);
                    for i in 0..200 {
                        let button = ui.horizontal(|ui| ui.button(format!("Song {i}"))).inner;
                        buttons.push((button.id.accesskit_id(), button.rect));
                    }
                });
        });
        output.textures_delta.clear();
        let update = output.platform_output.accesskit_update.unwrap();
        (update, buttons)
    }

    #[test]
    fn scrolling_a_long_list_changes_only_a_few_widgets() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        draw(&ctx, 100.0);
        let (before, _) = draw(&ctx, 100.0);
        let (after, buttons) = draw(&ctx, 163.0);

        let before: HashMap<_, _> = before.nodes.into_iter().collect();
        let changed = after
            .nodes
            .iter()
            .filter(|(id, node)| before.get(id) != Some(node))
            .count();
        assert!(changed < 10, "{changed} of {} changed", after.nodes.len());

        // Every widget is still where egui drew it, on screen or not.
        let places: HashMap<_, _> = in_window(after).nodes.into_iter().collect();
        for (id, rect) in buttons {
            let drawn = Rect {
                x0: rect.min.x.into(),
                y0: rect.min.y.into(),
                x1: rect.max.x.into(),
                y1: rect.max.y.into(),
            };
            assert_eq!(places[&id].bounds(), Some(drawn));
        }
    }
}
