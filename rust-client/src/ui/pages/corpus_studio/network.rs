//! Expressive domain & term network: proportional topic spheres with sample
//! previews, inline `source → target` term labels, explicit `+` action nodes,
//! and direct drag-to-move between topics.
use super::*;

#[derive(Clone, Copy)]
enum Node {
    Overview,
    Domain(usize),
    Term(usize),
    AddDomain,
    AddTerm,
}

impl Node {
    fn size(self) -> Vec2 {
        match self {
            Self::Term(_) => Vec2::new(142.0, 74.0),
            Self::AddDomain | Self::AddTerm => Vec2::new(124.0, 92.0),
            _ => Vec2::new(164.0, 128.0),
        }
    }
}

#[derive(Default)]
pub(super) struct Network {
    editor: GraphEditorState<usize, ()>,
    layout: ForceLayout<usize>,
    nodes: Vec<Node>,
    edges: Vec<(usize, usize)>,
    owners: Vec<usize>,
    query: Option<(Option<String>, String, usize, usize)>,
    total: usize,
    running: bool,
    follow_layout: bool,
    dragging_term: Option<usize>,
}

impl Network {
    pub fn invalidate(&mut self) {
        self.query = None;
    }

    fn sync(
        &mut self,
        controller: &mut CorpusStudioController,
        snapshot: &GraphSnapshot,
        limit: usize,
    ) {
        let scope = controller.selected_domain.as_deref();
        let query = (
            scope.map(str::to_owned),
            controller.node_search.trim().to_lowercase(),
            limit,
            snapshot.domains.len() + snapshot.nodes.len(),
        );
        if self.query.as_ref() == Some(&query) {
            return;
        }
        let rows = (scope.is_some() || !query.1.is_empty())
            .then(|| controller.term_index.rows(snapshot, scope, &query.1));
        let matching_groups = (!query.1.is_empty()).then(|| {
            rows.as_ref()
                .into_iter()
                .flat_map(|rows| rows.iter())
                .map(|&i| snapshot.nodes[i].domain_id.as_str())
                .collect::<HashSet<_>>()
                .into_iter()
                .filter_map(|id| layout_group(snapshot, scope, id))
                .collect::<HashSet<_>>()
        });
        let current = snapshot
            .domains
            .iter()
            .position(|domain| Some(domain.id.as_str()) == scope);
        self.nodes = vec![current.map_or(Node::Overview, Node::Domain)];
        self.nodes.extend(
            snapshot
                .domains
                .iter()
                .enumerate()
                .filter(|(i, domain)| {
                    domain.parent_id.as_deref() == scope
                        && matching_groups
                            .as_ref()
                            .is_none_or(|groups| groups.contains(i))
                })
                .map(|(i, _)| Node::Domain(i)),
        );
        let hubs: HashMap<_, _> = self
            .nodes
            .iter()
            .enumerate()
            .filter_map(|(i, node)| match node {
                Node::Domain(d) => Some((snapshot.domains[*d].id.as_str(), i)),
                _ => None,
            })
            .collect();
        self.edges = (1..self.nodes.len()).map(|i| (0, i)).collect();
        let mut groups: Vec<_> = (0..self.nodes.len()).collect();
        self.total = 0;

        // Explicit `+` action nodes right on the graph (zero mystery inputs).
        if query.1.is_empty() {
            if scope.is_none() {
                let idx = self.nodes.len();
                self.nodes.push(Node::AddDomain);
                self.edges.push((0, idx));
                groups.push(idx);
            } else if scope.is_some_and(|id| !is_wordbook_id(id)) {
                let term_idx = self.nodes.len();
                self.nodes.push(Node::AddTerm);
                self.edges.push((0, term_idx));
                groups.push(0);
                let domain_idx = self.nodes.len();
                self.nodes.push(Node::AddDomain);
                self.edges.push((0, domain_idx));
                groups.push(0);
            }
        }

        if let Some(rows) = rows {
            self.total = rows.len();
            let membership: HashMap<_, _> = snapshot
                .domains
                .iter()
                .map(|domain| {
                    let hub = layout_group(snapshot, scope, &domain.id)
                        .and_then(|i| hubs.get(snapshot.domains[i].id.as_str()).copied())
                        .unwrap_or(0);
                    (domain.id.as_str(), hub)
                })
                .collect();
            let mut buckets = vec![Vec::new(); self.nodes.len()];
            for &i in rows.iter() {
                let hub = membership
                    .get(snapshot.nodes[i].domain_id.as_str())
                    .copied()
                    .unwrap_or(0);
                buckets[hub].push(i);
            }
            let mut shown = 0;
            for row in 0..limit {
                for (hub, bucket) in buckets.iter().enumerate() {
                    if let Some(&term) = bucket.get(row) {
                        self.edges.push((hub, self.nodes.len()));
                        self.nodes.push(Node::Term(term));
                        groups.push(hub);
                        shown += 1;
                    }
                    if shown == limit {
                        break;
                    }
                }
                if shown == limit || shown == self.total {
                    break;
                }
            }
        }
        self.owners = groups.clone();
        self.layout.reset(
            self.nodes.iter().enumerate().map(|(id, &node)| ForceNode {
                id,
                size: node.size(),
                group: groups[id],
            }),
            self.edges.iter().copied(),
        );
        self.running = true;
        self.follow_layout = true;
        self.editor.canvas.fit_pending = true;
        self.query = Some(query);
    }
}

fn term_pair_label(node: &GraphNode, language: UiLanguage) -> String {
    let primary = preferred_language_index(language);
    let secondary = if primary == 1 { 0 } else { 1 };
    let a = node
        .values
        .get(primary)
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let b = node
        .values
        .get(secondary)
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match (a, b) {
        (Some(lhs), Some(rhs)) if lhs != rhs => format!("{lhs} → {rhs}"),
        (Some(lhs), _) => lhs.to_owned(),
        (None, Some(rhs)) => rhs.to_owned(),
        (None, None) => node_label(node, language).to_owned(),
    }
}

fn domain_has_cues(snapshot: &GraphSnapshot, domain_id: &str) -> bool {
    domain_path(snapshot, domain_id)
        .iter()
        .rev()
        .find(|domain| domain.cue_words.is_some())
        .is_some_and(|domain| {
            domain
                .cue_words
                .as_ref()
                .is_some_and(|words| !words.is_empty())
        })
}

fn paint_dashed_circle(painter: &egui::Painter, center: Pos2, radius: f32, stroke: Stroke) {
    const SEGMENTS: usize = 16;
    const ARC_RATIO: f32 = 0.56;
    let step = std::f32::consts::TAU / SEGMENTS as f32;
    for i in 0..SEGMENTS {
        let a0 = i as f32 * step;
        let a1 = a0 + step * ARC_RATIO;
        let p0 = center + Vec2::angled(a0) * radius;
        let pm = center + Vec2::angled((a0 + a1) * 0.5) * radius;
        let p1 = center + Vec2::angled(a1) * radius;
        painter.line_segment([p0, pm], stroke);
        painter.line_segment([pm, p1], stroke);
    }
}

fn paint_directed_trigger(
    painter: &egui::Painter,
    from: Pos2,
    from_r: f32,
    to: Pos2,
    to_r: f32,
    color: Color32,
) {
    let delta = to - from;
    let dist = delta.length();
    if dist <= from_r + to_r + 6.0 {
        return;
    }
    let dir = delta / dist;
    let start = from + dir * (from_r + 2.0);
    let end = to - dir * (to_r + 3.0);
    let stroke = Stroke::new(1.5, color);
    painter.line_segment([start, end], stroke);
    let perp = Vec2::new(-dir.y, dir.x);
    let head_len = 6.5;
    let head_w = 3.4;
    let tip_back = end - dir * head_len;
    painter.line_segment([end, tip_back + perp * head_w], stroke);
    painter.line_segment([end, tip_back - perp * head_w], stroke);
}

fn term_activation_summary(
    controller: &CorpusStudioController,
    snapshot: &GraphSnapshot,
    term: &GraphNode,
    language: UiLanguage,
) -> String {
    let domain_on = domain_effective_enabled(controller, snapshot, &term.domain_id);
    if !controller.displayed_node_enabled(term) || !domain_on {
        return tr(language, "Disabled").to_owned();
    }
    if !term.inherit_domain && term.activation == CorpusActivation::Always {
        return tr(language, "Always active").to_owned();
    }
    if term.inherit_domain {
        return domain_rules::summary(snapshot, &term.domain_id, language);
    }
    let mut sources: Vec<&str> = Vec::new();
    for edge in &snapshot.edges {
        if edge.enabled && edge.target_id == term.id && edge.kind == GraphEdgeKind::Trigger {
            let label = endpoint_label(snapshot, &edge.source_id, language);
            if !sources.contains(&label) {
                sources.push(label);
                if sources.len() >= 3 {
                    break;
                }
            }
        }
    }
    if !sources.is_empty() {
        return format!("← {}", sources.join(" / "));
    }
    tr(language, "Match directly").to_owned()
}

fn domain_sample_preview(
    snapshot: &GraphSnapshot,
    domain_id: &str,
    language: UiLanguage,
) -> Option<String> {
    let mut samples = Vec::new();
    for node in &snapshot.nodes {
        if !node.promptable {
            continue;
        }
        if domain_contains(snapshot, domain_id, &node.domain_id) {
            let label = node_label(node, language).trim();
            if !label.is_empty() {
                samples.push(label);
                if samples.len() >= 2 {
                    break;
                }
            }
        }
    }
    (!samples.is_empty()).then(|| samples.join(" · "))
}

pub(super) fn render(
    controller: &mut CorpusStudioController,
    snapshot: &GraphSnapshot,
    ui: &mut egui::Ui,
    language: UiLanguage,
    height: f32,
) {
    let top = ui.cursor().top();
    let mut network = std::mem::take(&mut controller.domain_network);
    network.sync(
        controller,
        snapshot,
        if ui.ctx().content_rect().width() < 600.0 {
            16
        } else {
            64
        },
    );
    let shown = network
        .nodes
        .iter()
        .filter(|node| matches!(node, Node::Term(_)))
        .count();

    if shown < network.total {
        ui.horizontal(|ui| {
            ui.weak(format!(
                "{shown} / {} {}",
                network.total,
                tr(language, "terms")
            ));
            if ui.small_button(tr(language, "Browse terms")).clicked() {
                controller.view = CorpusView::List;
            }
        });
    } else if network.total == 0 && !controller.node_search.trim().is_empty() {
        ui.weak(tr(language, "No matching terms"));
    }

    let (canvas, response) = ui.allocate_exact_size(
        Vec2::new(
            ui.available_width(),
            (height - (ui.cursor().top() - top)).max(160.0),
        ),
        Sense::click_and_drag(),
    );
    let mut viewport = graph_canvas::canvas_viewport(ui, canvas);
    viewport
        .painter()
        .rect_filled(canvas, 8, graph_style::CANVAS_FILL);
    network.editor.canvas.min_zoom = 0.08;
    network.editor.canvas.max_zoom = 3.0;
    network.editor.canvas.resize_viewport(canvas.size());
    if network.running && !ui.input(|i| i.pointer.any_down()) {
        let started = Instant::now();
        for _ in 0..6 {
            network.running = network.layout.step(1.0 / 60.0);
            if !network.running || started.elapsed() >= Duration::from_millis(2) {
                break;
            }
        }
        network.editor.canvas.fit_pending |= network.follow_layout;
        if network.running {
            ui.ctx().request_repaint();
        }
    }
    let mut graph_rects: Vec<_> = network
        .nodes
        .iter()
        .enumerate()
        .map(|(i, node)| {
            let p = network.layout.positions[&i];
            let mut center = Pos2::new(p[0], p[1]) + node.size() * 0.5;
            if canvas.width() < canvas.height() {
                center = Pos2::new(center.y, center.x);
            }
            Rect::from_center_size(center, node.size())
        })
        .collect();
    let in_domain = controller.selected_domain.is_some()
        && matches!(network.nodes.first(), Some(Node::Domain(_)));

    // Keep non-member nodes (direct terms & `+ Add term`) strictly outside every
    // child sub-domain's enclosing circle in graph coordinates so nothing ever
    // gets visually trapped inside a sibling/child boundary.
    if in_domain {
        let mut child_bounds: Vec<(usize, Pos2, f32)> = Vec::new();
        for (i, &node) in network.nodes.iter().enumerate().skip(1) {
            if matches!(node, Node::Domain(_)) {
                let members: Vec<usize> = network
                    .nodes
                    .iter()
                    .enumerate()
                    .filter(|&(m, n)| {
                        matches!(n, Node::Term(_)) && network.owners.get(m) == Some(&i)
                    })
                    .map(|(m, _)| m)
                    .collect();
                let (c, r) = if members.is_empty() {
                    (graph_rects[i].center(), 64.0)
                } else {
                    let sum = members
                        .iter()
                        .fold(Vec2::ZERO, |acc, &m| acc + graph_rects[m].center().to_vec2());
                    let c = (sum / members.len() as f32).to_pos2();
                    let max_r = members
                        .iter()
                        .map(|&m| {
                            let half = graph_rects[m].width().max(graph_rects[m].height()) * 0.42;
                            graph_rects[m].center().distance(c) + half
                        })
                        .fold(0.0_f32, f32::max);
                    (c, (max_r + 26.0).max(72.0))
                };
                child_bounds.push((i, c, r));
            }
        }
        let mut direct_indices: Vec<usize> = Vec::new();
        for (m, &node) in network.nodes.iter().enumerate().skip(1) {
            if matches!(node, Node::Term(_) | Node::AddTerm | Node::AddDomain)
                && network.owners.get(m) == Some(&0)
            {
                direct_indices.push(m);
            }
        }
        for _ in 0..3 {
            for &m in &direct_indices {
                let half = graph_rects[m].width().max(graph_rects[m].height()) * 0.44;
                for &(_, c, r) in &child_bounds {
                    let p = graph_rects[m].center();
                    let min_dist = r + half + 28.0;
                    let delta = p - c;
                    let dist = delta.length();
                    if dist < min_dist {
                        let dir = if dist > 1e-3 {
                            delta / dist
                        } else {
                            Vec2::new(-1.0, 0.35).normalized()
                        };
                        let new_center = c + dir * min_dist;
                        graph_rects[m] = Rect::from_center_size(new_center, graph_rects[m].size());
                    }
                }
            }
            // Gently separate pushed-out direct nodes from each other.
            for a_idx in 0..direct_indices.len() {
                for b_idx in (a_idx + 1)..direct_indices.len() {
                    let a = direct_indices[a_idx];
                    let b = direct_indices[b_idx];
                    let delta = graph_rects[b].center() - graph_rects[a].center();
                    let dist = delta.length();
                    let min_sep = 110.0;
                    if dist < min_sep {
                        let dir = if dist > 1e-3 {
                            delta / dist
                        } else {
                            Vec2::new(0.0, 1.0)
                        };
                        let push = dir * ((min_sep - dist) * 0.5);
                        graph_rects[a] = graph_rects[a].translate(-push);
                        graph_rects[b] = graph_rects[b].translate(push);
                    }
                }
            }
        }
    }
    if network.editor.canvas.fit_pending {
        if let Some(bounds) = graph_rects.iter().copied().reduce(|a, b| a.union(b)) {
            let fit_bounds = if in_domain {
                bounds.expand(bounds.size().max_elem() * 0.16 + 28.0)
            } else {
                bounds
            };
            network
                .editor
                .canvas
                .fit_to_bounds(fit_bounds, canvas.size(), Node::Overview.size());
        }
        network.editor.canvas.fit_pending = false;
    }
    let touch = network
        .editor
        .handle_navigation(canvas, &response, &viewport, true, true);
    if touch {
        viewport.disable();
    }
    if response.double_clicked() {
        network.editor.canvas.fit_pending = true;
        network.follow_layout = true;
    }
    if response.dragged()
        || touch
        || ui.input(|i| {
            i.pointer.hover_pos().is_some_and(|p| canvas.contains(p))
                && i.smooth_scroll_delta != Vec2::ZERO
        })
    {
        network.follow_layout = false;
    }
    if network.dragging_term.is_none()
        && response.dragged_by(egui::PointerButton::Primary)
        && !touch
        && !ui.input(|i| i.key_down(egui::Key::Space) || i.any_touches())
    {
        network.editor.canvas.pan += ui.input(|i| i.pointer.delta());
    }

    let zoom = network.editor.canvas.zoom;
    let rects: Vec<_> = graph_rects
        .iter()
        .map(|rect| {
            network
                .editor
                .canvas
                .graph_rect(canvas, rect.min.into(), rect.size())
        })
        .collect();
    let centers: Vec<_> = rects
        .iter()
        .map(|rect| rect.center() - Vec2::new(0.0, rect.height() * 0.16))
        .collect();
    let radii: Vec<_> = network
        .nodes
        .iter()
        .map(|node| match node {
            Node::Term(_) => (11.5 * zoom).clamp(4.5, 22.0),
            Node::AddDomain | Node::AddTerm => (20.0 * zoom).clamp(8.0, 34.0),
            Node::Overview => (26.0 * zoom).clamp(10.0, 48.0),
            Node::Domain(d) => {
                let count = controller
                    .term_index
                    .counts
                    .get(&snapshot.domains[*d].id)
                    .map_or(0, |c| c.0);
                let base = (20.0 + (count as f32).sqrt() * 2.4).clamp(20.0, 42.0);
                (base * zoom).clamp(10.0, 66.0)
            }
        })
        .collect();

    let in_overview = controller.selected_domain.is_none() && controller.node_search.trim().is_empty();

    // Precompute enclosing circles for child sub-domains and the outer current domain
    // when viewing inside a domain (containment view: zero radial spoke clutter).
    struct ClusterCircle {
        node_idx: usize,
        domain_idx: usize,
        center: Pos2,
        radius: f32,
    }
    let mut child_clusters: Vec<ClusterCircle> = Vec::new();
    let mut parent_cluster: Option<ClusterCircle> = None;
    if in_domain {
        for (i, &node) in network.nodes.iter().enumerate().skip(1) {
            if let Node::Domain(d) = node {
                let members: Vec<usize> = network
                    .nodes
                    .iter()
                    .enumerate()
                    .filter(|&(m, n)| {
                        matches!(n, Node::Term(_)) && network.owners.get(m) == Some(&i)
                    })
                    .map(|(m, _)| m)
                    .collect();
                let (c, r) = if members.is_empty() {
                    (centers[i], (36.0 * zoom).clamp(18.0, 56.0))
                } else {
                    let sum = members
                        .iter()
                        .fold(Vec2::ZERO, |acc, &m| acc + centers[m].to_vec2());
                    let c = (sum / members.len() as f32).to_pos2();
                    let max_r = members
                        .iter()
                        .map(|&m| {
                            let pad = (rects[m].width().max(rects[m].height()) * 0.40)
                                .max(radii[m] + 16.0 * zoom);
                            centers[m].distance(c) + pad
                        })
                        .fold(0.0_f32, f32::max);
                    (c, (max_r + 18.0 * zoom).max((44.0 * zoom).clamp(22.0, 68.0)))
                };
                child_clusters.push(ClusterCircle {
                    node_idx: i,
                    domain_idx: d,
                    center: c,
                    radius: r,
                });
            }
        }
        if let Some(&Node::Domain(parent_d)) = network.nodes.first() {
            let direct_nodes: Vec<usize> = network
                .nodes
                .iter()
                .enumerate()
                .skip(1)
                .filter(|&(m, n)| {
                    matches!(n, Node::Term(_) | Node::AddTerm) && network.owners.get(m) == Some(&0)
                })
                .map(|(m, _)| m)
                .collect();
            let mut bounds: Option<Rect> = None;
            for cl in &child_clusters {
                let r = Rect::from_center_size(cl.center, Vec2::splat(cl.radius * 2.0));
                bounds = Some(bounds.map_or(r, |b| b.union(r)));
            }
            for &m in &direct_nodes {
                let pad = (rects[m].width().max(rects[m].height()) * 0.42)
                    .max(radii[m] + 16.0 * zoom);
                let r = Rect::from_center_size(centers[m], Vec2::splat(pad * 2.0));
                bounds = Some(bounds.map_or(r, |b| b.union(r)));
            }
            let c0 = bounds.map_or(centers[0], |b| b.center());
            let mut max_r = 0.0_f32;
            for cl in &child_clusters {
                max_r = max_r.max(cl.center.distance(c0) + cl.radius);
            }
            for &m in &direct_nodes {
                let pad = (rects[m].width().max(rects[m].height()) * 0.42)
                    .max(radii[m] + 16.0 * zoom);
                max_r = max_r.max(centers[m].distance(c0) + pad);
            }
            let r0 = (max_r + 22.0 * zoom).max((64.0 * zoom).clamp(32.0, 96.0));
            parent_cluster = Some(ClusterCircle {
                node_idx: 0,
                domain_idx: parent_d,
                center: c0,
                radius: r0,
            });
        }
    }

    let pointer_pos = viewport
        .ctx()
        .pointer_hover_pos()
        .filter(|p| canvas.contains(*p));
    let hovered = pointer_pos.and_then(|p| {
        rects
            .iter()
            .enumerate()
            .filter(|&(i, rect)| {
                if in_domain && matches!(network.nodes[i], Node::Domain(_)) {
                    return false;
                }
                rect.expand(4.0).contains(p)
            })
            .min_by(|(a, _), (b, _)| {
                centers[*a]
                    .distance_sq(p)
                    .total_cmp(&centers[*b].distance_sq(p))
            })
            .map(|(i, _)| i)
    });
    let hovered_cluster = if in_domain && hovered.is_none() {
        pointer_pos.and_then(|p| {
            child_clusters
                .iter()
                .filter(|cl| cl.center.distance(p) <= cl.radius)
                .min_by(|a, b| {
                    a.center
                        .distance_sq(p)
                        .total_cmp(&b.center.distance_sq(p))
                })
                .map(|cl| cl.node_idx)
        })
    } else {
        None
    };
    let selected = network.nodes.iter().position(|node| {
        matches!(node, Node::Term(i)
        if controller.selected_node.as_deref() == Some(snapshot.nodes[*i].id.as_str()))
    });
    let colors: Vec<_> = network
        .nodes
        .iter()
        .map(|node| match node {
            Node::Overview => graph_style::NODE_MUTED,
            Node::Domain(i) => domain_color(&snapshot.domains[*i].id),
            Node::Term(i) => domain_color(&snapshot.nodes[*i].domain_id),
            Node::AddDomain | Node::AddTerm => crate::ui::theme::text_weak(),
        })
        .collect();

    let drop_target_domain = network.dragging_term.and_then(|term_idx| {
        let p = pointer_pos?;
        if in_domain {
            // Check child enclosing circles first (drag IN to sub-domain).
            if let Some(cl) = child_clusters
                .iter()
                .filter(|cl| cl.center.distance(p) <= cl.radius)
                .min_by(|a, b| a.center.distance_sq(p).total_cmp(&b.center.distance_sq(p)))
            {
                let domain = &snapshot.domains[cl.domain_idx];
                if !is_wordbook_id(&domain.id) && domain.id != snapshot.nodes[term_idx].domain_id {
                    return Some((cl.node_idx, cl.domain_idx));
                }
                return None;
            }
            // Dropped outside child circles while inside parent domain (drag OUT to parent).
            if let Some(parent) = &parent_cluster {
                let domain = &snapshot.domains[parent.domain_idx];
                if !is_wordbook_id(&domain.id) && domain.id != snapshot.nodes[term_idx].domain_id {
                    return Some((parent.node_idx, parent.domain_idx));
                }
            }
            return None;
        }
        let hovered_idx = hovered?;
        if let Node::Domain(d) = network.nodes[hovered_idx] {
            let domain = &snapshot.domains[d];
            if !is_wordbook_id(&domain.id) && domain.id != snapshot.nodes[term_idx].domain_id {
                return Some((hovered_idx, d));
            }
        }
        None
    });

    // Paint enclosing domain circles behind nodes when inside a domain.
    if in_domain {
        let painter = viewport.painter();
        if let Some(parent) = &parent_cluster {
            let domain = &snapshot.domains[parent.domain_idx];
            let enabled = domain_effective_enabled(controller, snapshot, &domain.id);
            let is_drop = drop_target_domain.is_some_and(|(idx, _)| idx == parent.node_idx);
            let accent = if enabled {
                colors[parent.node_idx]
            } else {
                graph_style::NODE_MUTED.gamma_multiply(0.50)
            };
            painter.circle_filled(
                parent.center,
                parent.radius,
                graph_style::CANVAS_FILL.lerp_to_gamma(accent, if is_drop { 0.08 } else { 0.025 }),
            );
            painter.circle_stroke(
                parent.center,
                parent.radius,
                Stroke::new(
                    if is_drop { 1.6 } else { 1.0 },
                    accent.gamma_multiply(if is_drop { 0.72 } else { 0.24 }),
                ),
            );
            if enabled && domain_has_cues(snapshot, &domain.id) {
                paint_dashed_circle(
                    painter,
                    parent.center,
                    parent.radius + 4.0,
                    Stroke::new(1.0, accent.gamma_multiply(0.45)),
                );
            }
            let count = controller
                .term_index
                .counts
                .get(&domain.id)
                .map_or(0, |c| c.0);
            let header = format!("{} · {count}", domain_label(domain, language));
            let galley = painter.layout_no_wrap(
                header,
                egui::FontId::proportional((12.0 * zoom).clamp(10.0, 15.0)),
                if enabled {
                    accent.gamma_multiply(0.85)
                } else {
                    crate::ui::theme::text_weak()
                },
            );
            painter.galley(
                Pos2::new(
                    parent.center.x - galley.size().x * 0.5,
                    parent.center.y - parent.radius - galley.size().y - 6.0,
                ),
                galley,
                crate::ui::theme::text_weak(),
            );
        }

        for cl in &child_clusters {
            let domain = &snapshot.domains[cl.domain_idx];
            let enabled = domain_effective_enabled(controller, snapshot, &domain.id);
            let is_drop = drop_target_domain.is_some_and(|(idx, _)| idx == cl.node_idx);
            let is_hover = hovered_cluster == Some(cl.node_idx);
            let highlighted = is_drop || is_hover;
            let accent = if enabled {
                colors[cl.node_idx]
            } else {
                graph_style::NODE_MUTED.gamma_multiply(0.50)
            };
            painter.circle_filled(
                cl.center,
                cl.radius,
                graph_style::CANVAS_FILL.lerp_to_gamma(
                    accent,
                    if highlighted {
                        0.11
                    } else if enabled {
                        0.055
                    } else {
                        0.025
                    },
                ),
            );
            painter.circle_stroke(
                cl.center,
                cl.radius,
                Stroke::new(
                    if highlighted { 1.6 } else { 1.1 },
                    accent.gamma_multiply(if highlighted { 0.78 } else { 0.36 }),
                ),
            );
            if enabled && domain_has_cues(snapshot, &domain.id) {
                paint_dashed_circle(
                    painter,
                    cl.center,
                    cl.radius + 4.0,
                    Stroke::new(1.0, accent.gamma_multiply(0.52)),
                );
            }
            let count = controller
                .term_index
                .counts
                .get(&domain.id)
                .map_or(0, |c| c.0);
            let header = format!("{} · {count}", domain_label(domain, language));
            let galley = painter.layout_no_wrap(
                header.clone(),
                egui::FontId::proportional((12.0 * zoom).clamp(10.0, 15.0)),
                if enabled {
                    accent
                } else {
                    crate::ui::theme::text_weak()
                },
            );
            let label_pos = Pos2::new(
                cl.center.x - galley.size().x * 0.5,
                cl.center.y - cl.radius + 6.0,
            );
            painter.galley(label_pos, galley, graph_style::NODE_TEXT);

            if is_hover && network.dragging_term.is_none() {
                viewport.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                egui::Tooltip::always_open(
                    viewport.ctx().clone(),
                    viewport.layer_id(),
                    viewport.make_persistent_id(("corpus_cluster_tip", cl.node_idx)),
                    egui::PopupAnchor::Pointer,
                )
                .show(|ui| {
                    ui.strong(&header);
                    ui.weak(tr(language, if enabled { "Enabled" } else { "Disabled" }));
                    ui.label(domain_rules::summary(snapshot, &domain.id, language));
                });
                if response.secondary_clicked()
                    && !touch
                    && !controller.pending
                {
                    let next_enabled = !controller.displayed_domain_enabled(domain);
                    controller.send(Command::PutDomain(GraphDomain {
                        enabled: next_enabled,
                        ..domain.clone()
                    }));
                } else if response.clicked()
                    && !touch
                    && !controller.draft_dirty
                    && !controller.pending
                {
                    controller.adding_domain = false;
                    controller.select_domain(Some(domain));
                }
            }
        }
    }

    let focused_node = hovered.or(selected);
    let mut trigger_peers: HashSet<usize> = HashSet::new();
    let mut active_triggers: Vec<(usize, usize)> = Vec::new();
    if let Some(focus_idx) = focused_node
        && let Node::Term(focus_term) = network.nodes[focus_idx]
    {
        let focus_id = snapshot.nodes[focus_term].id.as_str();
        let mut id_to_vis: HashMap<&str, usize> = HashMap::new();
        for (vis_idx, &n) in network.nodes.iter().enumerate() {
            if let Node::Term(ti) = n {
                id_to_vis.insert(snapshot.nodes[ti].id.as_str(), vis_idx);
            }
        }
        for edge in &snapshot.edges {
            if edge.source_id == focus_id {
                if let Some(&target_vis) = id_to_vis.get(edge.target_id.as_str()) {
                    if target_vis != focus_idx {
                        active_triggers.push((focus_idx, target_vis));
                        trigger_peers.insert(target_vis);
                    }
                }
            } else if edge.target_id == focus_id {
                if let Some(&source_vis) = id_to_vis.get(edge.source_id.as_str()) {
                    if source_vis != focus_idx {
                        active_triggers.push((source_vis, focus_idx));
                        trigger_peers.insert(source_vis);
                    }
                }
            }
        }
    }

    // Overview / search hub-and-spoke wires (omitted inside a domain where containment circles replace spokes).
    if !in_domain {
        let mut wires = egui::Mesh::default();
        for &(a, b) in &network.edges {
            let direction = (centers[b] - centers[a]).normalized();
            let node_b_disabled = match network.nodes[b] {
                Node::Domain(d) => {
                    !domain_effective_enabled(controller, snapshot, &snapshot.domains[d].id)
                }
                Node::Term(t) => {
                    let term = &snapshot.nodes[t];
                    !controller.displayed_node_enabled(term)
                        || !domain_effective_enabled(controller, snapshot, &term.domain_id)
                }
                _ => false,
            };
            let node_b_always = matches!(
                network.nodes[b],
                Node::Term(t) if !node_b_disabled && snapshot.nodes[t].activation == CorpusActivation::Always
            );
            let focused = focused_node.is_some_and(|i| i == a || i == b);
            let alpha = if node_b_disabled {
                if focused { 0.20 } else { 0.08 }
            } else if node_b_always {
                if focused { 0.24 } else { 0.12 }
            } else if matches!(network.nodes[a], Node::Overview) && !focused {
                0.14
            } else if focused {
                0.70
            } else {
                0.22
            };
            graph_canvas::mesh_line(
                &mut wires,
                centers[a] + direction * radii[a],
                centers[b] - direction * radii[b],
                if focused && !node_b_disabled && !node_b_always {
                    1.7
                } else {
                    0.9
                },
                [colors[a], colors[b]].map(|color| color.gamma_multiply(alpha)),
            );
        }
        viewport.painter().add(wires);
    }

    // Reveal explicit term-to-term trigger arrows only for the focused term
    for &(src, dst) in &active_triggers {
        paint_directed_trigger(
            viewport.painter(),
            centers[src],
            radii[src],
            centers[dst],
            radii[dst],
            colors[src].gamma_multiply(0.82),
        );
    }

    for (i, &node) in network.nodes.iter().enumerate() {
        if in_domain && matches!(node, Node::Domain(_)) {
            continue;
        }
        if !viewport.is_rect_visible(rects[i].expand(28.0)) {
            continue;
        }
        let painter = viewport.painter();
        let is_drop_target = drop_target_domain.is_some_and(|(idx, _)| idx == i);
        let is_trigger_peer = trigger_peers.contains(&i);
        let highlighted =
            hovered == Some(i) || selected == Some(i) || is_drop_target || is_trigger_peer;

        match node {
            Node::AddDomain | Node::AddTerm => {
                let label = tr(
                    language,
                    if matches!(node, Node::AddDomain) {
                        if in_domain {
                            "New group"
                        } else {
                            "New domain"
                        }
                    } else {
                        "Add term"
                    },
                );
                let stroke_color = if highlighted {
                    crate::ui::theme::text_strong()
                } else {
                    crate::ui::theme::text_weak().gamma_multiply(0.7)
                };
                if highlighted {
                    painter.circle_filled(
                        centers[i],
                        radii[i],
                        crate::ui::theme::text_strong().gamma_multiply(0.06),
                    );
                }
                painter.circle_stroke(
                    centers[i],
                    radii[i],
                    Stroke::new(if highlighted { 1.5 } else { 1.1 }, stroke_color),
                );
                let arm = (radii[i] * 0.36).clamp(4.0, 9.0);
                painter.line_segment(
                    [
                        centers[i] - Vec2::new(arm, 0.0),
                        centers[i] + Vec2::new(arm, 0.0),
                    ],
                    Stroke::new(1.5, stroke_color),
                );
                painter.line_segment(
                    [
                        centers[i] - Vec2::new(0.0, arm),
                        centers[i] + Vec2::new(0.0, arm),
                    ],
                    Stroke::new(1.5, stroke_color),
                );
                let galley = painter.layout_no_wrap(
                    label.to_owned(),
                    egui::FontId::proportional((12.0 * zoom).clamp(9.0, 16.0)),
                    stroke_color,
                );
                painter.galley(
                    Pos2::new(centers[i].x - galley.size().x * 0.5, centers[i].y + radii[i] + 5.0),
                    galley,
                    stroke_color,
                );
                let hit = viewport
                    .interact(
                        rects[i].expand(4.0),
                        viewport.make_persistent_id(("corpus_add", i)),
                        if controller.draft_dirty || controller.pending {
                            Sense::hover()
                        } else {
                            Sense::click()
                        },
                    )
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                if hit.secondary_clicked() && !touch && !controller.pending {
            if let Node::Domain(d) = node {
                let domain = &snapshot.domains[d];
                let next_enabled = !controller.displayed_domain_enabled(domain);
                controller.send(Command::PutDomain(GraphDomain {
                    enabled: next_enabled,
                    ..domain.clone()
                }));
            }
        }
        if hit.clicked() && !touch && !controller.draft_dirty && !controller.pending {
                    match node {
                        Node::AddDomain => {
                            controller.adding_domain = true;
                            controller.focus_new_domain = true;
                            controller.new_domain_title.clear();
                        }
                        Node::AddTerm => {
                            let domain = controller.selected_domain.clone();
                            controller.create_node(domain.as_deref());
                        }
                        _ => {}
                    }
                }
                continue;
            }
            _ => {}
        }

        let (title, preview, count, enabled, always_active, cue_gated) = match node {
            Node::Overview => (
                tr(language, "All domains").to_owned(),
                None,
                Some(snapshot.nodes.iter().filter(|n| n.promptable).count()),
                true,
                false,
                false,
            ),
            Node::Domain(d) => {
                let domain = &snapshot.domains[d];
                let sample = in_overview
                    .then(|| domain_sample_preview(snapshot, &domain.id, language))
                    .flatten();
                let domain_on = domain_effective_enabled(controller, snapshot, &domain.id);
                (
                    domain_label(domain, language).into_owned(),
                    sample,
                    Some(
                        controller
                            .term_index
                            .counts
                            .get(&domain.id)
                            .map_or(0, |count| count.0),
                    ),
                    domain_on,
                    false,
                    domain_on && domain_has_cues(snapshot, &domain.id),
                )
            }
            Node::Term(t) => {
                let term = &snapshot.nodes[t];
                let active = controller.displayed_node_enabled(term)
                    && domain_effective_enabled(controller, snapshot, &term.domain_id);
                (
                    term_pair_label(term, language),
                    None,
                    None,
                    active,
                    active && !term.inherit_domain && term.activation == CorpusActivation::Always,
                    false,
                )
            }
            Node::AddDomain | Node::AddTerm => unreachable!(),
        };

        let accent = if enabled {
            colors[i]
        } else {
            graph_style::NODE_MUTED.gamma_multiply(0.50)
        };
        if highlighted {
            painter.circle_filled(
                centers[i],
                radii[i] + if is_drop_target { 8.0 } else { 5.0 },
                accent.gamma_multiply(if is_drop_target { 0.24 } else { 0.14 }),
            );
        }
        painter.circle_filled(
            centers[i],
            radii[i],
            if count.is_some() {
                graph_style::CANVAS_FILL.lerp_to_gamma(accent, if enabled { 0.16 } else { 0.05 })
            } else if enabled {
                accent
            } else {
                // Hollow ring for disabled terms: structurally distinct at a glance
                graph_style::CANVAS_FILL
            },
        );
        painter.circle_stroke(
            centers[i],
            radii[i],
            Stroke::new(if highlighted { 2.0 } else { 1.2 }, accent),
        );
        if always_active {
            painter.circle_stroke(
                centers[i],
                radii[i] + 3.0,
                Stroke::new(1.0, accent.gamma_multiply(0.70)),
            );
        }
        if cue_gated {
            paint_dashed_circle(
                painter,
                centers[i],
                radii[i] + 3.5,
                Stroke::new(1.0, accent.gamma_multiply(0.55)),
            );
        }
        if let Some(count) = count {
            painter.text(
                centers[i],
                egui::Align2::CENTER_CENTER,
                count,
                egui::FontId::proportional((radii[i] * 0.38).clamp(8.5, 20.0)),
                if enabled {
                    graph_style::NODE_TEXT
                } else {
                    crate::ui::theme::text_weak()
                },
            );
        }

        let mut job = egui::text::LayoutJob::simple(
            title.clone(),
            egui::FontId::proportional((12.5 * zoom).clamp(9.0, 18.0)),
            if enabled {
                graph_style::NODE_TEXT
            } else {
                crate::ui::theme::text_weak()
            },
            rects[i].width().max(72.0),
        );
        job.wrap.max_rows = 2;
        job.halign = egui::Align::Center;
        let galley = painter.layout_job(job);
        let label_y = centers[i].y + radii[i] + 5.0;
        let label_h = galley.size().y;
        painter.galley(Pos2::new(centers[i].x, label_y), galley, graph_style::NODE_TEXT);

        if let Some(preview_text) = preview
            && zoom >= 0.65
        {
            let mut pjob = egui::text::LayoutJob::simple(
                preview_text,
                egui::FontId::proportional((10.5 * zoom).clamp(8.5, 13.0)),
                crate::ui::theme::text_weak(),
                rects[i].width().max(84.0),
            );
            pjob.wrap.max_rows = 1;
            pjob.halign = egui::Align::Center;
            let pgalley = painter.layout_job(pjob);
            painter.galley(
                Pos2::new(centers[i].x, label_y + label_h + 2.0),
                pgalley,
                crate::ui::theme::text_weak(),
            );
        }

        let sense = if controller.draft_dirty || controller.pending {
            Sense::hover()
        } else if matches!(node, Node::Term(_)) {
            Sense::click_and_drag()
        } else {
            Sense::click()
        };
        let hit = viewport
            .interact(
                rects[i].expand(4.0),
                viewport.make_persistent_id(("corpus_ball", i)),
                sense,
            )
            .on_hover_cursor(egui::CursorIcon::PointingHand);

        if let Node::Term(t) = node {
            if hit.drag_started() && !touch && !controller.draft_dirty && !controller.pending {
                network.dragging_term = Some(t);
            }
        }

        if hovered == Some(i) && network.dragging_term.is_none() {
            hit.clone().on_hover_ui(|ui| {
                ui.strong(&title);
                match node {
                    Node::Domain(d) => {
                        let domain = &snapshot.domains[d];
                        let domain_on = domain_effective_enabled(controller, snapshot, &domain.id);
                        ui.weak(tr(language, if domain_on { "Enabled" } else { "Disabled" }));
                        ui.label(domain_rules::summary(
                            snapshot,
                            &domain.id,
                            language,
                        ));
                    }
                    Node::Term(t) => {
                        let term = &snapshot.nodes[t];
                        ui.label(domain_path_label(snapshot, &term.domain_id, language));
                        ui.weak(term_activation_summary(controller, snapshot, term, language));
                    }
                    Node::Overview => {
                        ui.label(format!(
                            "{} {}",
                            snapshot.nodes.iter().filter(|n| n.promptable).count(),
                            tr(language, "terms")
                        ));
                    }
                    Node::AddDomain | Node::AddTerm => {}
                }
            });
        }
        if hit.secondary_clicked() && !touch && !controller.pending {
            if let Node::Domain(d) = node {
                let domain = &snapshot.domains[d];
                let next_enabled = !controller.displayed_domain_enabled(domain);
                controller.send(Command::PutDomain(GraphDomain {
                    enabled: next_enabled,
                    ..domain.clone()
                }));
            }
        }
        if hit.clicked() && !touch && !controller.draft_dirty && !controller.pending {
            match node {
                Node::Domain(d) => {
                    controller.adding_domain = false;
                    controller.select_domain(Some(&snapshot.domains[d]));
                }
                Node::Term(t) => controller.select_node(&snapshot.nodes[t]),
                Node::Overview => {
                    controller.adding_domain = false;
                    controller.select_domain(None);
                }
                Node::AddDomain | Node::AddTerm => {}
            }
        }
    }

    // Handle direct drag-to-move of a term node onto another domain sphere.
    if let Some(term_idx) = network.dragging_term {
        if let Some(pos) = pointer_pos {
            let label = term_pair_label(&snapshot.nodes[term_idx], language);
            let painter = viewport.painter();
            let galley = painter.layout_no_wrap(
                label,
                egui::FontId::proportional(12.0),
                crate::ui::theme::text_strong(),
            );
            let pill = Rect::from_center_size(
                pos + Vec2::new(0.0, -18.0),
                galley.size() + Vec2::new(16.0, 8.0),
            );
            painter.rect_filled(pill, 8.0, crate::ui::theme::surface_card());
            painter.rect_stroke(
                pill,
                8.0,
                Stroke::new(1.0, crate::ui::theme::border()),
                egui::StrokeKind::Inside,
            );
            painter.galley(
                pill.min + Vec2::new(8.0, 4.0),
                galley,
                crate::ui::theme::text_strong(),
            );
        }
        if !ui.input(|i| i.pointer.primary_down()) {
            if let Some((_, domain_idx)) = drop_target_domain {
                let term = &snapshot.nodes[term_idx];
                let target_domain = &snapshot.domains[domain_idx];
                controller.send(Command::SetNodeState(NodeState {
                    ids: vec![term.id.clone()],
                    enabled: None,
                    domain_id: Some(target_domain.id.clone()),
                    inherit_domain: None,
                }));
            }
            network.dragging_term = None;
        }
    }

    controller.domain_network = network;
}
