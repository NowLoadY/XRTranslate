use crate::audio_studio::graph::{
    ApplicationSelection, AsrInputMode, AudioGraph, AudioNode, AudioNodeKind, AudioProcessor,
    DeviceId, GraphEndpoint, GraphPosition, LinkId, NodeId, PortId, SystemAudioCapture,
    SystemCapturePolicy, VoiceMeeterBus,
};
use crate::audio_studio::{
    AudioDeviceRole, AudioStudioLifecycle, AudioStudioSignalLevels, AudioStudioUiAction,
    AudioStudioUiSnapshot, HostAudioDevice, HostAudioSnapshot, RouteRiskReport, RouteRiskSeverity,
    VoiceMeeterEdition, VoiceMeeterSnapshot,
};
use crate::i18n::{tr, tr_dynamic};
use crate::ui::{
    components, graph_canvas,
    graph_editor::{
        GraphEditHistory, GraphEditorState, GraphShortcut, LayeredLayoutOptions, LayoutNode,
        layered_layout,
    },
    graph_style,
};
use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Id, Pos2, Rect, RichText, Sense, Stroke, Vec2,
};
use std::collections::{HashMap, HashSet};

const NODE_WIDTH: f32 = 212.0;
const NODE_BASE_HEIGHT: f32 = 64.0;
const NODE_CONTROL_HEIGHT: f32 = 76.0;
const NODE_SYSTEM_AUDIO_HEIGHT: f32 = 104.0;
const CONTROL_MIN_ZOOM: f32 = 0.68;
const NODE_HEADER_HEIGHT: f32 = 30.0;
const PORT_RADIUS: f32 = 4.4;
const VOICEMEETER_GAME_MIC_EXTRA_HEIGHT: f32 = 54.0;

const INK: Color32 = graph_style::INK;
const MUTED: Color32 = graph_style::MUTED;
const GRID: Color32 = graph_style::GRID;
const LINK: Color32 = graph_style::LINK;
const LINK_INACTIVE: Color32 = graph_style::LINK_INACTIVE;
const LINK_SELECTED: Color32 = graph_style::LINK_SELECTED;
const INPUT_PORT: Color32 = graph_style::GRAPH_ACCENT;
const OUTPUT_PORT: Color32 = graph_style::GRAPH_ACCENT;
const SIDECHAIN_PORT: Color32 = Color32::from_rgb(116, 108, 88);
const ERROR: Color32 = Color32::from_rgb(132, 62, 62);
const WARNING: Color32 = Color32::from_rgb(143, 105, 44);
const SUCCESS: Color32 = Color32::from_rgb(48, 91, 78);

#[derive(Clone, Debug)]
struct AudioStudioCanvasState {
    show_graph: bool,
    editor: GraphEditorState<NodeId, LinkId, GraphEndpoint, GraphEndpoint>,
    history: GraphEditHistory<AudioGraph>,
    rename_graph: Option<String>,
    pending_graph_delete: bool,
    pending_safe_reset: bool,
    signal_envelopes: HashMap<LinkId, f32>,
    last_signal_update_seconds: Option<f64>,
}

impl Default for AudioStudioCanvasState {
    fn default() -> Self {
        Self {
            show_graph: !cfg!(target_os = "android"),
            editor: Default::default(),
            history: Default::default(),
            rename_graph: None,
            pending_graph_delete: false,
            pending_safe_reset: false,
            signal_envelopes: HashMap::new(),
            last_signal_update_seconds: None,
        }
    }
}

impl std::ops::Deref for AudioStudioCanvasState {
    type Target = GraphEditorState<NodeId, LinkId, GraphEndpoint, GraphEndpoint>;

    fn deref(&self) -> &Self::Target {
        &self.editor
    }
}

impl std::ops::DerefMut for AudioStudioCanvasState {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.editor
    }
}

#[derive(Clone, Copy)]
struct NodePalette {
    accent: Color32,
}

fn node_palette(kind: &AudioNodeKind) -> NodePalette {
    let accent = match kind {
        AudioNodeKind::Microphone { .. } => Color32::from_rgb(76, 132, 108),
        AudioNodeKind::SystemAudio { .. } => Color32::from_rgb(68, 126, 148),
        AudioNodeKind::TextToSpeech => Color32::from_rgb(126, 96, 156),
        AudioNodeKind::Media { .. } => Color32::from_rgb(148, 118, 76),
        AudioNodeKind::Mixer => Color32::from_rgb(92, 112, 138),
        AudioNodeKind::Processing { .. } => Color32::from_rgb(84, 116, 172),
        AudioNodeKind::AsrTap => Color32::from_rgb(68, 142, 96),
        AudioNodeKind::MonitorOutput { .. } => Color32::from_rgb(96, 112, 124),
        AudioNodeKind::GameMicrophoneOutput { .. } => Color32::from_rgb(76, 118, 152),
    };
    NodePalette { accent }
}

fn is_gain_node(node: &AudioNode) -> bool {
    matches!(
        node.kind,
        AudioNodeKind::Processing {
            processor: AudioProcessor::Gain { .. },
        }
    )
}

fn gain_node_value(node: &AudioNode) -> f32 {
    if let AudioNodeKind::Processing {
        processor: AudioProcessor::Gain { gain_db },
    } = node.kind
    {
        gain_db
    } else {
        0.0
    }
}

fn node_size(node: &AudioNode) -> Vec2 {
    if is_gain_node(node) {
        return Vec2::splat(42.0);
    }
    match &node.kind {
        AudioNodeKind::Processing {
            processor: AudioProcessor::NoiseGate { .. },
        } => return Vec2::new(204.0, 68.0),
        AudioNodeKind::Processing {
            processor: AudioProcessor::Compressor { .. },
        } => return Vec2::new(204.0, 102.0),
        AudioNodeKind::Processing {
            processor: AudioProcessor::Limiter { .. },
        } => return Vec2::new(204.0, 72.0),
        AudioNodeKind::Processing {
            processor: AudioProcessor::Ducker { .. },
        } => return Vec2::new(204.0, 92.0),
        AudioNodeKind::AsrTap => return Vec2::new(168.0, NODE_BASE_HEIGHT),
        AudioNodeKind::Mixer => return Vec2::new(196.0, NODE_BASE_HEIGHT),
        _ => {}
    }
    let height = if matches!(node.kind, AudioNodeKind::SystemAudio { .. }) {
        NODE_SYSTEM_AUDIO_HEIGHT
    } else if matches!(
        node.kind,
        AudioNodeKind::Microphone { .. }
            | AudioNodeKind::Media { .. }
            | AudioNodeKind::TextToSpeech
            | AudioNodeKind::MonitorOutput { .. }
            | AudioNodeKind::GameMicrophoneOutput { .. }
    ) {
        NODE_CONTROL_HEIGHT
    } else {
        NODE_BASE_HEIGHT
    };
    Vec2::new(NODE_WIDTH, height)
}

fn node_size_in_graph(
    graph: &AudioGraph,
    node: &AudioNode,
    host_audio: &HostAudioSnapshot,
) -> Vec2 {
    let mut size = node_size(node);
    if matches!(node.kind, AudioNodeKind::Mixer) {
        let ports = input_ports(graph, node);
        let connected = ports.len().saturating_sub(1) as f32;
        size.y = (NODE_HEADER_HEIGHT + 14.0 + connected * 25.0 + 20.0).max(NODE_BASE_HEIGHT);
    }
    if voicemeeter_target(node, host_audio).is_some() {
        size.y += VOICEMEETER_GAME_MIC_EXTRA_HEIGHT;
    }
    size
}

struct VoiceMeeterTarget<'a> {
    device: &'a HostAudioDevice,
    snapshot: &'a VoiceMeeterSnapshot,
}

fn voicemeeter_target<'a>(
    node: &AudioNode,
    host_audio: &'a HostAudioSnapshot,
) -> Option<VoiceMeeterTarget<'a>> {
    if !matches!(node.kind, AudioNodeKind::GameMicrophoneOutput { .. }) {
        return None;
    }
    let snapshot = host_audio.voicemeeter.as_ref()?;
    let candidates = host_audio
        .devices
        .iter()
        .filter(|device| device.role == AudioDeviceRole::GameMicrophoneSink)
        .collect::<Vec<_>>();
    let device = node
        .kind
        .selected_device()
        .and_then(|selected| {
            candidates
                .iter()
                .find(|device| &device.id == selected)
                .copied()
        })
        .or_else(|| match candidates.as_slice() {
            [device] => Some(*device),
            _ => None,
        })?;
    device.voicemeeter_strip_index?;
    Some(VoiceMeeterTarget { device, snapshot })
}

fn selected_voicemeeter_bus(node: &AudioNode) -> VoiceMeeterBus {
    match node.kind {
        AudioNodeKind::GameMicrophoneOutput {
            voicemeeter_bus, ..
        } => voicemeeter_bus.unwrap_or(VoiceMeeterBus::B1),
        _ => VoiceMeeterBus::B1,
    }
}

fn paired_recording_device(bus: VoiceMeeterBus) -> &'static str {
    match bus {
        VoiceMeeterBus::B1 => "Voicemeeter Out B1",
        VoiceMeeterBus::B2 => "Voicemeeter AUX Out B2",
        VoiceMeeterBus::B3 => "Voicemeeter VAIO3 Out B3",
    }
}

fn node_kind_label(kind: &AudioNodeKind) -> &'static str {
    match kind {
        AudioNodeKind::Microphone { .. } => "Capture · Microphone",
        AudioNodeKind::SystemAudio {
            capture: SystemAudioCapture::Endpoint { .. },
        } => "Capture · Output endpoint",
        AudioNodeKind::SystemAudio {
            capture: SystemAudioCapture::Application { .. },
        } => "Capture · Application audio",
        AudioNodeKind::TextToSpeech => "Source · TTS",
        AudioNodeKind::Media { .. } => "Source · Media / BGM",
        AudioNodeKind::Mixer => "Route · Mixer",
        AudioNodeKind::Processing { .. } => "DSP · Processor",
        AudioNodeKind::AsrTap => "Sink · ASR",
        AudioNodeKind::MonitorOutput { .. } => "Sink · Monitor",
        AudioNodeKind::GameMicrophoneOutput { .. } => "Output · App microphone",
    }
}

fn node_description(graph: &AudioGraph, node: &AudioNode) -> String {
    match &node.kind {
        AudioNodeKind::Microphone { .. } => "Your live voice".into(),
        AudioNodeKind::SystemAudio {
            capture: SystemAudioCapture::Endpoint { capture_policy, .. },
        } => match capture_policy {
            SystemCapturePolicy::AllEndpointAudio => {
                "Every app playing on this output device".into()
            }
            SystemCapturePolicy::ExcludeOwnProcessAudio => {
                "Endpoint audio; XRTranslate audio excluded".into()
            }
            SystemCapturePolicy::SuppressDuringOwnTts => {
                "Endpoint audio; ASR pauses during XRTranslate TTS".into()
            }
        },
        AudioNodeKind::SystemAudio {
            capture: SystemAudioCapture::Application { application, .. },
        } => application.as_ref().map_or_else(
            || "Choose one application's audio".into(),
            |application| format!("Only {} and its child processes", application.display_name),
        ),
        AudioNodeKind::TextToSpeech => "Synthesized translation speech".into(),
        AudioNodeKind::Media {
            source,
            loop_playback,
        } => match source {
            Some(source) if *loop_playback => format!("Looping · {source}"),
            Some(source) => source.clone(),
            None => "Choose BGM in Media Player".into(),
        },
        AudioNodeKind::Mixer => downstream_asr_input_mode(graph, &node.id).map_or_else(
            || "Combine synchronized audio streams".into(),
            |input_mode| {
                format!(
                    "Available recognition inputs · Active: {}",
                    input_mode.label()
                )
            },
        ),
        AudioNodeKind::Processing { processor } => match processor {
            AudioProcessor::Gain { gain_db } => format!("{gain_db:+.0} dB"),
            AudioProcessor::NoiseGate { threshold_db } => {
                format!("Opens above {threshold_db:.0} dBFS and stays open through short pauses")
            }
            AudioProcessor::Compressor {
                threshold_db,
                ratio,
            } => format!("{threshold_db:.0} dB · {ratio:.1}:1"),
            AudioProcessor::Limiter { ceiling_db } => format!("Ceiling {ceiling_db:.0} dB"),
            AudioProcessor::Ducker { attenuation_db } => format!("{attenuation_db:.0} dB"),
        },
        AudioNodeKind::AsrTap => current_asr_input_mode(graph).map_or_else(
            || "No recognition input is switched on".into(),
            |input_mode| format!("Active recognition path · {}", input_mode.label()),
        ),
        AudioNodeKind::MonitorOutput { .. } => "What you hear locally".into(),
        AudioNodeKind::GameMicrophoneOutput { follow_tts: true, .. } => {
            "TTS on: translated speech only, including silence while waiting. TTS off: your original microphone.".into()
        }
        AudioNodeKind::GameMicrophoneOutput { .. } => {
            "XRTranslate mix → microphone input of another app".into()
        }
    }
}

fn downstream_asr_input_mode(graph: &AudioGraph, start: &NodeId) -> Option<AsrInputMode> {
    let mut visited = HashSet::new();
    let mut pending = vec![start.clone()];
    while let Some(node_id) = pending.pop() {
        if !visited.insert(node_id.clone()) {
            continue;
        }
        if let Some(node) = graph.node(&node_id)
            && !node.bypassed
            && matches!(node.kind, AudioNodeKind::AsrTap)
        {
            return current_asr_input_mode(graph);
        }
        pending.extend(
            graph
                .links
                .iter()
                .filter(|link| link.from.node_id == node_id)
                .filter(|link| {
                    graph
                        .node(&link.to.node_id)
                        .is_some_and(|node| !node.bypassed)
                })
                .map(|link| link.to.node_id.clone()),
        );
    }
    None
}

fn current_asr_input_mode(graph: &AudioGraph) -> Option<AsrInputMode> {
    crate::audio_studio::controller::derive_asr_input_mode(graph).ok()
}

fn input_ports(graph: &AudioGraph, node: &AudioNode) -> Vec<PortId> {
    if matches!(node.kind, AudioNodeKind::Mixer) {
        let mut ports = graph
            .links
            .iter()
            .filter(|link| link.to.node_id == node.id)
            .map(|link| link.to.port_id.clone())
            .collect::<Vec<_>>();
        ports.sort_by(|left, right| {
            left.mixer_input_index()
                .cmp(&right.mixer_input_index())
                .then_with(|| left.0.cmp(&right.0))
        });
        ports.dedup();
        let placeholder = PortId::mixer_input(
            ports
                .iter()
                .filter_map(PortId::mixer_input_index)
                .max()
                .map_or(0, |index| index.saturating_add(1)),
        );
        ports.push(placeholder);
        return ports;
    }
    let mut ports = Vec::new();
    if node.kind.accepts_input(&PortId::input()) {
        ports.push(PortId::input());
    }
    if node.kind.accepts_input(&PortId::sidechain()) {
        ports.push(PortId::sidechain());
    }
    ports
}

fn output_ports(node: &AudioNode) -> Vec<PortId> {
    node.kind
        .provides_output(&PortId::audio())
        .then(|| PortId::audio())
        .into_iter()
        .collect()
}

fn port_color(port: &PortId, output: bool) -> Color32 {
    if port.0 == PortId::SIDECHAIN {
        SIDECHAIN_PORT
    } else if output {
        OUTPUT_PORT
    } else {
        INPUT_PORT
    }
}

fn graph_bounds(graph: &AudioGraph, host_audio: &HostAudioSnapshot) -> Option<Rect> {
    graph.nodes.iter().fold(None, |bounds, node| {
        let rect = Rect::from_min_size(
            Pos2::new(node.position.x, node.position.y),
            node_size_in_graph(graph, node, host_audio),
        );
        Some(bounds.map_or(rect, |current: Rect| current.union(rect)))
    })
}

fn auto_layout_graph(graph: &AudioGraph, host_audio: &HostAudioSnapshot) -> AudioGraph {
    let mut arranged = graph.clone();
    let movements = layered_layout(
        graph.nodes.iter().map(|node| LayoutNode {
            id: node.id.clone(),
            size: node_size_in_graph(graph, node, host_audio),
        }),
        graph
            .links
            .iter()
            .map(|link| (link.from.node_id.clone(), link.to.node_id.clone())),
        LayeredLayoutOptions {
            horizontal_gap: 96.0,
            vertical_gap: 28.0,
            ..LayeredLayoutOptions::default()
        },
    );
    for movement in movements {
        if let Some(node) = arranged
            .nodes
            .iter_mut()
            .find(|node| node.id == movement.node_id)
        {
            node.position = GraphPosition {
                x: movement.position[0],
                y: movement.position[1],
            };
        }
    }
    arranged
}

fn display_position(state: &AudioStudioCanvasState, node: &AudioNode) -> GraphPosition {
    let position = state.display_position(&node.id, [node.position.x, node.position.y]);
    GraphPosition {
        x: position[0],
        y: position[1],
    }
}

fn node_rect(
    graph: &AudioGraph,
    canvas: Rect,
    state: &AudioStudioCanvasState,
    node: &AudioNode,
    host_audio: &HostAudioSnapshot,
) -> Rect {
    let position = display_position(state, node);
    state.canvas.graph_rect(
        canvas,
        [position.x, position.y],
        node_size_in_graph(graph, node, host_audio),
    )
}

fn port_y_offset(
    graph: &AudioGraph,
    node: &AudioNode,
    port: &PortId,
    output: bool,
    node_height: f32,
) -> f32 {
    if is_gain_node(node) {
        node_height * 0.5
    } else if port.0 == PortId::SIDECHAIN {
        node_height - 13.0
    } else if !output && matches!(node.kind, AudioNodeKind::Mixer) {
        let ports = input_ports(graph, node);
        let row = ports
            .iter()
            .position(|candidate| candidate == port)
            .unwrap_or_default();
        let is_placeholder = row + 1 == ports.len()
            && !graph
                .links
                .iter()
                .any(|l| l.to.node_id == node.id && &l.to.port_id == port);
        if is_placeholder && row > 0 {
            NODE_HEADER_HEIGHT + 14.0 + (row as f32 - 1.0) * 25.0 + 21.0
        } else {
            NODE_HEADER_HEIGHT + 14.0 + row as f32 * 25.0
        }
    } else {
        node_height * 0.5
    }
}

fn port_position(
    graph: &AudioGraph,
    node: &AudioNode,
    rect: Rect,
    port: &PortId,
    output: bool,
    zoom: f32,
) -> Pos2 {
    let unscaled_h = rect.height() / zoom.max(0.05);
    let y = rect.top() + port_y_offset(graph, node, port, output, unscaled_h) * zoom;
    Pos2::new(if output { rect.right() } else { rect.left() }, y)
}

#[derive(Clone, Copy, Default)]
struct DragAlignmentGuides {
    snap_x: Option<f32>,
    snap_y: Option<f32>,
}

fn update_drag_alignment(
    graph: &AudioGraph,
    host_audio: &HostAudioSnapshot,
    state: &mut AudioStudioCanvasState,
    alt_held: bool,
) -> DragAlignmentGuides {
    if alt_held || state.drag_origins.len() != 1 {
        state.set_drag_snap_offset(Vec2::ZERO);
        return DragAlignmentGuides::default();
    }
    let Some(drag_id) = state.drag_node.clone() else {
        state.set_drag_snap_offset(Vec2::ZERO);
        return DragAlignmentGuides::default();
    };
    let Some(drag_node) = graph.node(&drag_id) else {
        state.set_drag_snap_offset(Vec2::ZERO);
        return DragAlignmentGuides::default();
    };
    let raw = state.raw_drag_position(&drag_id, [drag_node.position.x, drag_node.position.y]);
    let drag_size = node_size_in_graph(graph, drag_node, host_audio);
    let raw_center_x = raw[0] + drag_size.x * 0.5;
    let raw_center_y = raw[1] + drag_size.y * 0.5;
    let snap_threshold = 6.0 / state.canvas.zoom.clamp(0.4, 1.6);

    let mut best_dx: Option<(f32, f32)> = None;
    let mut best_dy: Option<(f32, f32)> = None;

    let consider_snap = |slot: &mut Option<(f32, f32)>, delta: f32, guide: f32| {
        if delta.abs() <= snap_threshold && slot.is_none_or(|(best, _)| delta.abs() < best.abs()) {
            *slot = Some((delta, guide));
        }
    };

    // Snap directly connected ports first so wires become crisp horizontal lines
    for link in &graph.links {
        if link.from.node_id == drag_id
            && !state.drag_origins.contains_key(&link.to.node_id)
            && let Some(target) = graph.node(&link.to.node_id)
        {
            let target_size = node_size_in_graph(graph, target, host_audio);
            let from_y =
                raw[1] + port_y_offset(graph, drag_node, &link.from.port_id, true, drag_size.y);
            let to_y = target.position.y
                + port_y_offset(graph, target, &link.to.port_id, false, target_size.y);
            consider_snap(&mut best_dy, to_y - from_y, to_y);
        } else if link.to.node_id == drag_id
            && !state.drag_origins.contains_key(&link.from.node_id)
            && let Some(source) = graph.node(&link.from.node_id)
        {
            let source_size = node_size_in_graph(graph, source, host_audio);
            let to_y =
                raw[1] + port_y_offset(graph, drag_node, &link.to.port_id, false, drag_size.y);
            let from_y = source.position.y
                + port_y_offset(graph, source, &link.from.port_id, true, source_size.y);
            consider_snap(&mut best_dy, from_y - to_y, from_y);
        }
    }

    let snapped_port_y = best_dy.is_some();
    for other in &graph.nodes {
        if other.id == drag_id || state.drag_origins.contains_key(&other.id) {
            continue;
        }
        let other_size = node_size_in_graph(graph, other, host_audio);
        let other_center_x = other.position.x + other_size.x * 0.5;
        let other_center_y = other.position.y + other_size.y * 0.5;
        consider_snap(&mut best_dx, other.position.x - raw[0], other.position.x);
        consider_snap(&mut best_dx, other_center_x - raw_center_x, other_center_x);
        if !snapped_port_y {
            consider_snap(&mut best_dy, other_center_y - raw_center_y, other_center_y);
            consider_snap(&mut best_dy, other.position.y - raw[1], other.position.y);
        }
    }

    state.set_drag_snap_offset(Vec2::new(
        best_dx.map_or(0.0, |(dx, _)| dx),
        best_dy.map_or(0.0, |(dy, _)| dy),
    ));
    DragAlignmentGuides {
        snap_x: best_dx.map(|(_, gx)| gx),
        snap_y: best_dy.map(|(_, gy)| gy),
    }
}

fn paint_alignment_guides(
    ui: &egui::Ui,
    canvas: Rect,
    state: &AudioStudioCanvasState,
    guides: DragAlignmentGuides,
) {
    let stroke = Stroke::new(1.0, LINK_SELECTED.gamma_multiply(0.36));
    if let Some(gx) = guides.snap_x {
        let sx = canvas.left() + state.canvas.pan.x + gx * state.canvas.zoom;
        if sx >= canvas.left() && sx <= canvas.right() {
            ui.painter()
                .line_segment([Pos2::new(sx, canvas.top()), Pos2::new(sx, canvas.bottom())], stroke);
        }
    }
    if let Some(gy) = guides.snap_y {
        let sy = canvas.top() + state.canvas.pan.y + gy * state.canvas.zoom;
        if sy >= canvas.top() && sy <= canvas.bottom() {
            ui.painter()
                .line_segment([Pos2::new(canvas.left(), sy), Pos2::new(canvas.right(), sy)], stroke);
        }
    }
}

fn begin_audio_node_drag(
    ui: &egui::Ui,
    response: &egui::Response,
    state: &mut AudioStudioCanvasState,
    graph: &AudioGraph,
    node_id: &NodeId,
) {
    state.begin_node_drag(
        node_id.clone(),
        graph
            .nodes
            .iter()
            .map(|n| (n.id.clone(), [n.position.x, n.position.y])),
    );
    if let Some(initial) = ui.input(|i| {
        i.pointer
            .press_origin()
            .zip(i.pointer.latest_pos())
            .map(|(start, now)| now - start)
    }) {
        state.update_node_drag(initial - response.drag_delta());
    }
}

fn finish_audio_node_drag(
    graph: &AudioGraph,
    state: &mut AudioStudioCanvasState,
    commands: &mut Vec<CanvasCommand>,
) {
    for movement in state.finish_node_drag(Some(1.0)) {
        let unchanged = graph.node(&movement.node_id).is_some_and(|existing| {
            (existing.position.x - movement.position[0]).abs() <= 0.25
                && (existing.position.y - movement.position[1]).abs() <= 0.25
        });
        if !unchanged {
            commands.push(CanvasCommand::MoveNode {
                node_id: movement.node_id,
                position: GraphPosition {
                    x: movement.position[0],
                    y: movement.position[1],
                },
            });
        }
    }
}

fn endpoint_positions(
    graph: &AudioGraph,
    canvas: Rect,
    state: &AudioStudioCanvasState,
    host_audio: &HostAudioSnapshot,
) -> HashMap<GraphEndpoint, Pos2> {
    let mut positions = HashMap::new();
    for node in &graph.nodes {
        let rect = node_rect(graph, canvas, state, node, host_audio);
        for port in input_ports(graph, node) {
            positions.insert(
                GraphEndpoint {
                    node_id: node.id.clone(),
                    port_id: port.clone(),
                },
                port_position(graph, node, rect, &port, false, state.canvas.zoom),
            );
        }
        for port in output_ports(node) {
            positions.insert(
                GraphEndpoint {
                    node_id: node.id.clone(),
                    port_id: port.clone(),
                },
                port_position(graph, node, rect, &port, true, state.canvas.zoom),
            );
        }
    }
    positions
}

fn state_id(ui: &egui::Ui) -> Id {
    ui.make_persistent_id("audio_studio_canvas_state")
}

#[derive(Clone, Debug)]
enum CanvasCommand {
    DiscoverApplications,
    UpdateNode(AudioNode),
    ReplaceGraph(AudioGraph),
    MoveNode {
        node_id: NodeId,
        position: GraphPosition,
    },
    CommitWire(crate::ui::graph_editor::WireCommit<GraphEndpoint, GraphEndpoint, LinkId>),
    DeleteLink(LinkId),
    RemoveNode(NodeId),
    SetNodeDevice {
        node_id: NodeId,
        device_id: Option<DeviceId>,
    },
    SetSystemAudioCapture {
        node_id: NodeId,
        capture: SystemAudioCapture,
    },
    SetLinkEnabled {
        link_id: LinkId,
        enabled: bool,
    },
    SetNodeVoiceMeeterBus {
        node_id: NodeId,
        bus: Option<VoiceMeeterBus>,
    },
    SetNodeGain {
        node_id: NodeId,
        gain_db: f32,
    },
    SetNoiseGateThreshold {
        node_id: NodeId,
        threshold_db: f32,
    },
    ChooseMedia(NodeId),
    EnqueueTts {
        node_id: NodeId,
        text: String,
    },
}

fn render_graph_canvas(
    snapshot: &AudioStudioUiSnapshot,
    ui: &mut egui::Ui,
    state: &mut AudioStudioCanvasState,
    commands: &mut Vec<CanvasCommand>,
    actions: &mut Vec<AudioStudioUiAction>,
    language: crate::i18n::UiLanguage,
) {
    let graph = &snapshot.selected_graph;
    if state.editor.reset_for_graph(graph.id.0.clone()) {
        state.history.clear();
    }

    graph_style::canvas_frame().show(ui, |ui| {
        let size = Vec2::new(ui.available_width(), ui.available_height().max(240.0));
        let (canvas, response) = ui.allocate_exact_size(size, Sense::click_and_drag());
        state.canvas.resize_viewport(canvas.size());

        if state.canvas.fit_pending {
            if let Some(bounds) = graph_bounds(graph, &snapshot.host_audio) {
                state
                    .canvas
                    .fit_to_bounds(bounds, canvas.size(), Vec2::new(40.0, 32.0));
            } else {
                state.canvas.pan = Vec2::new(36.0, 36.0);
                state.canvas.zoom = 1.0;
            }
            state.canvas.fit_pending = false;
        }

        let pointer = response.interact_pointer_pos();
        let pointer_over_wheel_control = pointer.is_some_and(|pointer| {
            graph.nodes.iter().any(|node| {
                matches!(node.kind, AudioNodeKind::Processing { .. })
                    && node_rect(graph, canvas, state, node, &snapshot.host_audio).contains(pointer)
            })
        });

        let mut canvas_ui = graph_canvas::canvas_viewport(ui, canvas);
        if state.handle_navigation(
            canvas,
            &response,
            &canvas_ui,
            true,
            !pointer_over_wheel_control,
        ) {
            canvas_ui.disable();
        }
        graph_canvas::paint_grid(&canvas_ui, canvas, &state.canvas, GRID);

        let alt_held = canvas_ui.input(|i| i.modifiers.alt);
        let guides = update_drag_alignment(graph, &snapshot.host_audio, state, alt_held);
        let positions = endpoint_positions(graph, canvas, state, &snapshot.host_audio);
        let pointer_over_node = pointer.is_some_and(|pointer| {
            graph.nodes.iter().any(|node| {
                node_rect(graph, canvas, state, node, &snapshot.host_audio).contains(pointer)
            })
        });
        let pointer_over_link = pointer.is_some_and(|pointer| {
            crate::ui::graph_editor::closest_link(
                pointer,
                graph.links.iter().filter_map(|link| {
                    let (from, to) = (positions.get(&link.from)?, positions.get(&link.to)?);
                    Some((link.id.clone(), graph_canvas::bezier_points(*from, *to)))
                }),
                11.0,
            )
            .is_some()
        });
        let wire_cancelled = state.handle_secondary_wire_cancel(canvas, &canvas_ui);
        if response.secondary_clicked()
            && !wire_cancelled
            && !pointer_over_node
            && !pointer_over_link
        {
            state.add_node_center = response
                .interact_pointer_pos()
                .map(|pointer| state.canvas.graph_position(canvas, pointer));
        }
        if !wire_cancelled && !pointer_over_node && !pointer_over_link && !state.wire_active() {
            response.context_menu(|ui| {
                render_add_node_menu(snapshot, state, ui, actions);
            });
        }
        let selectable_nodes = graph
            .nodes
            .iter()
            .map(|node| {
                (
                    node.id.clone(),
                    node_rect(graph, canvas, state, node, &snapshot.host_audio),
                )
            })
            .collect::<Vec<_>>();
        state.handle_canvas_selection(
            &response,
            &canvas_ui,
            true,
            pointer_over_node,
            pointer_over_link,
            selectable_nodes,
        );
        let animated_signals = update_animated_signals(snapshot, state, &canvas_ui);
        paint_alignment_guides(&canvas_ui, canvas, state, guides);
        render_links(
            graph,
            &snapshot.host_audio,
            &snapshot.risk_report,
            &canvas_ui,
            &positions,
            &animated_signals,
            state,
            &response,
            commands,
            language,
        );
        let mut draw_order: Vec<usize> = (0..graph.nodes.len()).collect();
        draw_order.sort_by_key(|&idx| {
            let id = &graph.nodes[idx].id;
            (
                state.drag_origins.contains_key(id),
                state.selected_nodes.contains(id),
                idx,
            )
        });
        for idx in draw_order {
            let node = &graph.nodes[idx];
            render_node(
                graph,
                node,
                &snapshot.host_audio,
                &snapshot.risk_report,
                &snapshot.signal_levels,
                canvas,
                &mut canvas_ui,
                state,
                commands,
                language,
            );
        }

        let positions = endpoint_positions(graph, canvas, state, &snapshot.host_audio);
        render_wire_preview(&canvas_ui, state, &positions);
        finish_wire_drag(graph, &canvas_ui, state, &positions, commands);

        match crate::ui::graph_editor::shortcut(&canvas_ui) {
            Some(GraphShortcut::Delete) => {
                let (nodes, links) = state.take_selection();
                commands.extend(nodes.into_iter().map(CanvasCommand::RemoveNode));
                commands.extend(links.into_iter().map(CanvasCommand::DeleteLink));
            }
            Some(GraphShortcut::Cancel) => state.cancel_current_operation(),
            Some(GraphShortcut::Undo) => {
                if let Some(previous) = state.history.undo(graph.clone()) {
                    commands.push(CanvasCommand::ReplaceGraph(previous));
                }
            }
            Some(GraphShortcut::Redo) => {
                if let Some(next) = state.history.redo(graph.clone()) {
                    commands.push(CanvasCommand::ReplaceGraph(next));
                }
            }
            None => {}
        }

        if let Some(selection) = state.selection_rect() {
            graph_canvas::paint_selection_box(&canvas_ui, selection, LINK_SELECTED);
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn render_links(
    graph: &AudioGraph,
    host_audio: &HostAudioSnapshot,
    risks: &RouteRiskReport,
    ui: &egui::Ui,
    positions: &HashMap<GraphEndpoint, Pos2>,
    animated_signals: &AnimatedLinkSignals,
    state: &mut AudioStudioCanvasState,
    canvas_response: &egui::Response,
    commands: &mut Vec<CanvasCommand>,
    language: crate::i18n::UiLanguage,
) {
    let pointer = canvas_response.interact_pointer_pos();
    let closest = pointer.and_then(|pointer| {
        crate::ui::graph_editor::closest_link(
            pointer,
            graph.links.iter().filter_map(|link| {
                let (from, to) = (positions.get(&link.from)?, positions.get(&link.to)?);
                Some((link.id.clone(), graph_canvas::bezier_points(*from, *to)))
            }),
            12.0,
        )
    });
    if closest.is_some() && !state.wire_active() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    for link in &graph.links {
        let (Some(from), Some(to)) = (positions.get(&link.from), positions.get(&link.to)) else {
            continue;
        };
        let points = graph_canvas::bezier_points(*from, *to);
        let selected = state.selected_links.contains(&link.id);
        let hovered = closest.as_ref() == Some(&link.id);
        let risk_severity = risks
            .risks
            .iter()
            .filter(|risk| risk.link_ids.contains(&link.id))
            .map(|risk| risk.severity)
            .min_by_key(|severity| match severity {
                RouteRiskSeverity::Blocking => 0,
                RouteRiskSeverity::Warning => 1,
                RouteRiskSeverity::Info => 2,
            });
        let risk_color = match risk_severity {
            Some(RouteRiskSeverity::Blocking) => ERROR,
            Some(RouteRiskSeverity::Warning) => WARNING,
            Some(RouteRiskSeverity::Info) | None => LINK,
        };
        if !link.enabled && !selected {
            graph_canvas::paint_dashed_wire(
                ui,
                points,
                Stroke::new(if hovered { 2.2 } else { 1.5 }, LINK_INACTIVE),
            );
        } else {
            graph_canvas::paint_wire(
                ui,
                points,
                Stroke::new(
                    if selected {
                        3.2
                    } else if hovered {
                        2.7
                    } else {
                        2.0
                    },
                    if selected { LINK_SELECTED } else { risk_color },
                ),
            );
            if animated_signals.active.contains(&link.id) {
                let level = animated_signals
                    .levels
                    .get(&link.id)
                    .copied()
                    .unwrap_or(0.0);
                if level >= 0.001 {
                    paint_signal_particles(
                        ui,
                        points,
                        animated_signals.time_seconds,
                        level,
                        if selected { LINK_SELECTED } else { risk_color },
                        &link.id,
                    );
                }
            }
        }
    }
    let menu_id = ui.make_persistent_id("audio_studio_link_context");
    if !state.touch_navigating() && let Some(link_id) = closest {
        if canvas_response.double_clicked()
            && let Some(link) = graph.links.iter().find(|l| l.id == link_id)
        {
            let locked = graph.is_asr_pipeline_link(link)
                && host_audio.translation_workflow_locked_by.is_some();
            if !locked {
                commands.push(CanvasCommand::SetLinkEnabled {
                    link_id: link.id.clone(),
                    enabled: !link.enabled,
                });
            }
        } else if canvas_response.clicked_by(egui::PointerButton::Primary) {
            let extend = ui.input(|input| input.modifiers.shift || input.modifiers.ctrl);
            state.select_link(link_id, extend);
        } else if canvas_response.secondary_clicked() {
            state.select_link(link_id.clone(), false);
            ui.data_mut(|d| d.insert_temp(menu_id, link_id));
        }
    }
    if let Some(target_link_id) = ui.data(|d| d.get_temp::<LinkId>(menu_id)) {
        if let Some(link) = graph.links.iter().find(|l| l.id == target_link_id) {
            let locked = graph.is_asr_pipeline_link(link)
                && host_audio.translation_workflow_locked_by.is_some();
            canvas_response.context_menu(|ui| {
                ui.add_enabled_ui(!locked, |ui| {
                    let toggle_label = if link.enabled {
                        tr(language, "Disable")
                    } else {
                        tr(language, "Enable")
                    };
                    if components::button(ui, toggle_label).clicked() {
                        commands.push(CanvasCommand::SetLinkEnabled {
                            link_id: link.id.clone(),
                            enabled: !link.enabled,
                        });
                        ui.data_mut(|d| d.remove::<LinkId>(menu_id));
                        ui.close();
                    }
                    if components::button(ui, tr(language, "Disconnect")).clicked() {
                        commands.push(CanvasCommand::DeleteLink(link.id.clone()));
                        ui.data_mut(|d| d.remove::<LinkId>(menu_id));
                        ui.close();
                    }
                });
            });
        } else {
            ui.data_mut(|d| d.remove::<LinkId>(menu_id));
        }
    }
}

struct AnimatedLinkSignals {
    active: HashSet<LinkId>,
    levels: HashMap<LinkId, f32>,
    time_seconds: f64,
}

fn update_animated_signals(
    snapshot: &AudioStudioUiSnapshot,
    state: &mut AudioStudioCanvasState,
    ui: &egui::Ui,
) -> AnimatedLinkSignals {
    let graph = &snapshot.selected_graph;
    let active = active_link_ids(snapshot);
    let targets = link_signal_targets(graph, snapshot);
    let now = ui.input(|input| input.time);
    let elapsed = state
        .last_signal_update_seconds
        .replace(now)
        .map_or(1.0 / 30.0, |previous| (now - previous).clamp(0.0, 0.25)) as f32;

    state
        .signal_envelopes
        .retain(|link_id, _| graph.links.iter().any(|link| &link.id == link_id));
    for link in &graph.links {
        let target = if active.contains(&link.id) {
            targets.get(&link.id).copied().unwrap_or(0.0)
        } else {
            0.0
        }
        .clamp(0.0, 1.0);
        let envelope = state.signal_envelopes.entry(link.id.clone()).or_default();
        let time_constant = if target > *envelope { 0.055 } else { 0.32 };
        let blend = 1.0 - (-elapsed / time_constant).exp();
        *envelope += (target - *envelope) * blend;
        if envelope.abs() < 0.000_1 {
            *envelope = 0.0;
        }
    }

    if !active.is_empty() {
        // Metering is already performed in the audio callbacks. Repainting at
        // 40 Hz keeps motion smooth without tying UI work to the PCM rate.
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(25));
    }

    AnimatedLinkSignals {
        levels: active
            .iter()
            .map(|link_id| {
                (
                    link_id.clone(),
                    state.signal_envelopes.get(link_id).copied().unwrap_or(0.0),
                )
            })
            .collect(),
        active,
        time_seconds: now,
    }
}

fn active_link_ids(snapshot: &AudioStudioUiSnapshot) -> HashSet<LinkId> {
    let live_routing = snapshot.live_routing_matches_graph
        && matches!(snapshot.lifecycle, AudioStudioLifecycle::Active { .. });
    let translation = snapshot.host_audio.translation_workflow_running;
    if !live_routing && !translation {
        return HashSet::new();
    }

    let graph = &snapshot.selected_graph;
    let mut pending = graph
        .nodes
        .iter()
        .filter(|node| {
            (translation && matches!(node.kind, AudioNodeKind::AsrTap))
                || (live_routing
                    && matches!(
                        node.kind,
                        AudioNodeKind::MonitorOutput { .. }
                            | AudioNodeKind::GameMicrophoneOutput { .. }
                    ))
        })
        .map(|node| node.id.clone())
        .collect::<Vec<_>>();
    let mut visited_nodes = HashSet::new();
    let mut links = HashSet::new();
    while let Some(node_id) = pending.pop() {
        if !visited_nodes.insert(node_id.clone()) {
            continue;
        }
        for link in graph
            .links
            .iter()
            .filter(|link| link.enabled && link.to.node_id == node_id)
        {
            links.insert(link.id.clone());
            pending.push(link.from.node_id.clone());
        }
    }
    links
}

fn link_signal_targets(
    graph: &AudioGraph,
    snapshot: &AudioStudioUiSnapshot,
) -> HashMap<LinkId, f32> {
    let mut memo = HashMap::<NodeId, f32>::new();
    let mut visiting = HashSet::<NodeId>::new();
    graph
        .links
        .iter()
        .filter(|link| link.enabled)
        .map(|link| {
            let level = node_output_signal(
                graph,
                &link.from.node_id,
                snapshot,
                &mut memo,
                &mut visiting,
            );
            (link.id.clone(), level.clamp(0.0, 1.0))
        })
        .collect()
}

fn node_output_signal(
    graph: &AudioGraph,
    node_id: &NodeId,
    snapshot: &AudioStudioUiSnapshot,
    memo: &mut HashMap<NodeId, f32>,
    visiting: &mut HashSet<NodeId>,
) -> f32 {
    if let Some(level) = memo.get(node_id) {
        return *level;
    }
    if !visiting.insert(node_id.clone()) {
        return 0.0;
    }
    let Some(node) = graph.node(node_id) else {
        visiting.remove(node_id);
        return 0.0;
    };
    let level = match &node.kind {
        AudioNodeKind::Microphone { .. } => snapshot.signal_levels.microphone,
        AudioNodeKind::SystemAudio { .. } => snapshot.signal_levels.system_audio,
        AudioNodeKind::TextToSpeech => snapshot.signal_levels.tts,
        AudioNodeKind::Media { .. } => snapshot.signal_levels.media,
        AudioNodeKind::Mixer => graph
            .links
            .iter()
            .filter(|link| {
                link.enabled
                    && link.to.node_id == *node_id
                    && link.to.port_id.0 != PortId::SIDECHAIN
            })
            .map(|link| node_output_signal(graph, &link.from.node_id, snapshot, memo, visiting))
            .map(|input| input * input)
            .sum::<f32>()
            .sqrt()
            .clamp(0.0, 1.0),
        // Source meters already include the processing chain. Reapplying gains or
        // gates here would misrepresent the samples actually reaching the output.
        AudioNodeKind::Processing { .. } => graph
            .links
            .iter()
            .filter(|link| {
                link.enabled
                    && link.to.node_id == *node_id
                    && link.to.port_id.0 != PortId::SIDECHAIN
            })
            .map(|link| node_output_signal(graph, &link.from.node_id, snapshot, memo, visiting))
            .fold(0.0_f32, f32::max),
        AudioNodeKind::AsrTap
        | AudioNodeKind::MonitorOutput { .. }
        | AudioNodeKind::GameMicrophoneOutput { .. } => 0.0,
    };
    visiting.remove(node_id);
    memo.insert(node_id.clone(), level);
    level
}

fn paint_signal_particles(
    ui: &egui::Ui,
    points: [Pos2; 4],
    time_seconds: f64,
    level: f32,
    color: Color32,
    link_id: &LinkId,
) {
    if level < 0.001 {
        return;
    }

    const PARTICLES: usize = 4;
    const TRAIL_RADII: [f32; 3] = [1.0, 0.62, 0.34];

    // High sensitivity & large dynamic range:
    // Only active when sound is present; completely silent routes show zero particles.
    let boosted_level = ((level - 0.001) / 0.999 * 2.2).clamp(0.0, 1.0);
    let dynamic_factor = boosted_level.sqrt() * 0.75 + (boosted_level * boosted_level) * 0.25;
    let radius = 1.8 + dynamic_factor * 11.7;
    let trail_gap = 0.015 + dynamic_factor * 0.024;

    // True physical forward integration (Phase Accumulator):
    // Speed varies dynamically from 0.18 (idle) to 0.66 (energetic audio rush).
    // By accumulating delta phase: phase = (prev_phase + dt * speed),
    // particles accelerate strictly forward when speaking and smoothly decelerate without rewinding.
    let id = ui.make_persistent_id(("audio_signal_particle_phase", &link_id.0));
    let (last_time, prev_phase) = ui.memory(|m| {
        m.data.get_temp::<(f64, f32)>(id).unwrap_or_else(|| {
            let id_offset = (link_id.0.bytes().fold(0_u32, |hash, byte| {
                hash.wrapping_mul(31).wrapping_add(u32::from(byte))
            }) as f64
                / u32::MAX as f64) as f32;
            (time_seconds, id_offset)
        })
    });

    let dt = (time_seconds - last_time).clamp(0.0, 0.1) as f32;
    let speed = 0.18 + dynamic_factor * 0.48;
    let phase = (prev_phase + dt * speed).fract();

    ui.memory_mut(|m| {
        m.data.insert_temp(id, (time_seconds, phase));
    });

    for particle in 0..PARTICLES {
        let head = (phase + particle as f32 / PARTICLES as f32).fract();

        // Ambient glow halo on energetic voice/audio peaks
        if boosted_level > 0.05 {
            let lead_point = graph_canvas::cubic_point(points, head);
            let glow_alpha = (((boosted_level - 0.05) / 0.95) * 90.0).clamp(0.0, 85.0) as u8;
            let glow_color =
                Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), glow_alpha);
            ui.painter()
                .circle_filled(lead_point, radius * 1.85, glow_color);
        }

        for (trail_index, scale) in TRAIL_RADII.into_iter().enumerate() {
            let t = head - trail_index as f32 * trail_gap;
            if t < 0.0 {
                continue;
            }
            ui.painter()
                .circle_filled(graph_canvas::cubic_point(points, t), radius * scale, color);
        }
    }
}

fn render_gain_orb_node(
    graph: &AudioGraph,
    node: &AudioNode,
    host_audio: &HostAudioSnapshot,
    canvas: Rect,
    ui: &mut egui::Ui,
    state: &mut AudioStudioCanvasState,
    commands: &mut Vec<CanvasCommand>,
    language: crate::i18n::UiLanguage,
) {
    let rect = node_rect(graph, canvas, state, node, host_audio);
    let center = rect.center();
    let zoom = state.canvas.zoom;
    let radius = (rect.width() * 0.5).max(10.0);

    let id = ui.make_persistent_id(("audio_gain_orb", &node.id.0));
    let response = ui
        .interact(rect, id, Sense::click_and_drag())
        .on_hover_text(tr(
            language,
            "Scroll to adjust gain · Double-click to reset (0 dB)",
        ));

    let locked = graph.reaches_asr_sink(&node.id)
        && host_audio.translation_workflow_locked_by.is_some();
    response.context_menu(|ui| {
        for (label, db) in [
            ("Mute", -60.0),
            ("−6 dB", -6.0),
            ("0 dB (1.0x)", 0.0),
            ("+6 dB", 6.0),
            ("+12 dB", 12.0),
        ] {
            if components::button(ui, label).clicked() {
                commands.push(CanvasCommand::SetNodeGain {
                    node_id: node.id.clone(),
                    gain_db: db,
                });
                ui.close();
            }
        }
        ui.separator();
        if ui
            .add_enabled(!locked, egui::Button::new(tr(language, "Delete")))
            .clicked()
        {
            commands.push(CanvasCommand::RemoveNode(node.id.clone()));
            ui.close();
        }
    });

    // Selection
    if response.clicked() {
        let extend = ui.input(|input| input.modifiers.shift || input.modifiers.ctrl);
        state.select_node(node.id.clone(), extend);
    }

    // Double-click resets to 1.0x (0.0 dB)
    if response.double_clicked() {
        commands.push(CanvasCommand::SetNodeGain {
            node_id: node.id.clone(),
            gain_db: 0.0,
        });
    }

    let shift_held = ui.input(|i| i.modifiers.shift);
    let current_gain_db = gain_node_value(node);
    let mut linear_gain = 10.0_f32.powf(current_gain_db / 20.0);
    let mut changed_gain = false;

    // Shift + vertical drag adjusts gain smoothly; plain drag moves the orb on the canvas.
    if response.drag_started() && !shift_held {
        begin_audio_node_drag(ui, &response, state, graph, &node.id);
    }
    if response.dragged() {
        if state.drag_node.as_ref() == Some(&node.id) {
            state.update_node_drag(response.drag_delta());
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        } else if shift_held && !locked {
            linear_gain = (linear_gain - response.drag_delta().y * 0.015).clamp(0.0, 5.0);
            let new_gain_db = if linear_gain < 0.001 {
                -60.0
            } else {
                20.0 * linear_gain.log10()
            };
            commands.push(CanvasCommand::SetNodeGain {
                node_id: node.id.clone(),
                gain_db: new_gain_db,
            });
            changed_gain = true;
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
        }
    }
    if response.drag_stopped() && state.drag_node.as_ref() == Some(&node.id) {
        finish_audio_node_drag(graph, state, commands);
    }

    // Mouse wheel scroll adjustment:
    let is_hovered = response.hovered();
    if is_hovered && !response.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
    }
    let wheel_steps = if is_hovered && !locked {
        ui.input(|i| {
            let mut steps = 0.0_f32;
            for event in &i.raw.events {
                if let egui::Event::MouseWheel { delta, .. } = event {
                    if delta.y > 0.0 {
                        steps += 1.0;
                    } else if delta.y < 0.0 {
                        steps -= 1.0;
                    }
                }
            }
            steps
        })
    } else {
        0.0
    };

    if wheel_steps != 0.0 {
        linear_gain = ((linear_gain + wheel_steps * 0.1) * 10.0).round() / 10.0;
        linear_gain = linear_gain.clamp(0.0, 5.0);
        let new_gain_db = if linear_gain < 0.001 {
            -60.0
        } else {
            20.0 * linear_gain.log10()
        };
        commands.push(CanvasCommand::SetNodeGain {
            node_id: node.id.clone(),
            gain_db: new_gain_db,
        });
        changed_gain = true;
    }

    // Control state tracking:
    let now = ui.input(|i| i.time);
    let last_interact_id = id.with("last_interact");
    let mut last_interact = ui
        .data(|d| d.get_temp::<f64>(last_interact_id))
        .unwrap_or(0.0);
    if is_hovered || response.dragged() || changed_gain {
        last_interact = now;
        ui.data_mut(|d| d.insert_temp(last_interact_id, now));
    }
    let is_controlling = is_hovered || (now - last_interact) < 1.2;
    if is_controlling && !is_hovered {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(50));
    }

    let selected = state.selected_nodes.contains(&node.id);
    let border_color = if selected {
        LINK_SELECTED
    } else if is_controlling {
        INK
    } else {
        Color32::from_gray(186)
    };
    let stroke_width = if selected {
        2.0
    } else if is_controlling {
        1.4
    } else {
        1.1
    } * zoom;

    // 1. Unfilled sphere body remains transparent (per user: "球内没有水的部分保持透明")

    // 2. Liquid fill
    let fill_fraction = if linear_gain <= 1.0 {
        (linear_gain * 0.5).clamp(0.0, 0.5)
    } else {
        (0.5 + 0.125 * (linear_gain - 1.0)).clamp(0.5, 1.0)
    };
    let y_water = rect.bottom() - fill_fraction * (2.0 * radius);
    let dy_from_center = y_water - center.y;

    if fill_fraction > 0.002 {
        let tint = if selected || is_controlling {
            LINK_SELECTED
        } else {
            Color32::from_rgb(108, 136, 174)
        };
        let liquid_alpha = if is_controlling { 118 } else { 72 };
        let liquid_color =
            Color32::from_rgba_unmultiplied(tint.r(), tint.g(), tint.b(), liquid_alpha);
        let surface_color =
            Color32::from_rgba_unmultiplied(tint.r(), tint.g(), tint.b(), liquid_alpha + 55);

        if fill_fraction >= 0.995 || dy_from_center <= -radius {
            ui.painter().circle_filled(center, radius, liquid_color);
        } else if dy_from_center < radius {
            let half_chord = (radius * radius - dy_from_center * dy_from_center)
                .max(0.0)
                .sqrt();
            let left_intersect = Pos2::new(center.x - half_chord, y_water);
            let right_intersect = Pos2::new(center.x + half_chord, y_water);

            let start_angle = (dy_from_center / radius).clamp(-1.0, 1.0).asin();
            let steps = 28;
            let mut liquid_polygon = Vec::with_capacity(steps + 2);
            liquid_polygon.push(left_intersect);
            liquid_polygon.push(right_intersect);
            for i in 1..steps {
                let frac = i as f32 / steps as f32;
                let theta = start_angle + (std::f32::consts::PI - 2.0 * start_angle) * frac;
                let px = center.x + radius * theta.cos();
                let py = center.y + radius * theta.sin();
                liquid_polygon.push(Pos2::new(px, py));
            }
            ui.painter().add(egui::Shape::convex_polygon(
                liquid_polygon,
                liquid_color,
                Stroke::NONE,
            ));
            ui.painter().line_segment(
                [left_intersect, right_intersect],
                Stroke::new(1.1 * zoom, surface_color),
            );
        }
    }

    // 3. Subtle middle reference tick (1.0x unity)
    let mid_color = Color32::from_rgba_unmultiplied(
        border_color.r(),
        border_color.g(),
        border_color.b(),
        if is_controlling { 95 } else { 42 },
    );
    ui.painter().line_segment(
        [
            Pos2::new(center.x - radius * 0.65, center.y),
            Pos2::new(center.x + radius * 0.65, center.y),
        ],
        Stroke::new(0.8 * zoom, mid_color),
    );

    // 4. Crisp outer circle outline
    ui.painter()
        .circle_stroke(center, radius, Stroke::new(stroke_width, border_color));

    // 5. Value display floating ABOVE the ball when controlling or non-unity gain
    if is_controlling || current_gain_db.abs() >= 0.5 {
        let value_text = if linear_gain < 0.01 {
            tr(language, "Mute").to_owned()
        } else if is_controlling {
            if (linear_gain - 1.0).abs() < 0.02 {
                "1.0x (0 dB)".to_string()
            } else {
                format!("{:.1}x ({:+.1} dB)", linear_gain, current_gain_db)
            }
        } else {
            format!("{:+.0} dB", current_gain_db)
        };

        let label_pos = Pos2::new(center.x, rect.top() - 6.0 * zoom);
        ui.painter().text(
            label_pos,
            Align2::CENTER_BOTTOM,
            value_text,
            FontId::proportional((10.5 * zoom).clamp(8.5, 13.0)),
            if is_controlling { INK } else { MUTED },
        );
    }

    // 6. Ports (In on left, Out on right)
    for port in input_ports(graph, node) {
        render_port(
            graph, node, &port, false, rect, ui, state, host_audio, commands, language,
        );
    }
    for port in output_ports(node) {
        render_port(
            graph, node, &port, true, rect, ui, state, host_audio, commands, language,
        );
    }
}

fn render_node(
    graph: &AudioGraph,
    node: &AudioNode,
    host_audio: &HostAudioSnapshot,
    risks: &RouteRiskReport,
    signal_levels: &AudioStudioSignalLevels,
    canvas: Rect,
    ui: &mut egui::Ui,
    state: &mut AudioStudioCanvasState,
    commands: &mut Vec<CanvasCommand>,
    language: crate::i18n::UiLanguage,
) {
    if is_gain_node(node) {
        render_gain_orb_node(
            graph, node, host_audio, canvas, ui, state, commands, language,
        );
        return;
    }
    let rect = node_rect(graph, canvas, state, node, host_audio);
    let scale = state.canvas.zoom;
    let header = Rect::from_min_max(
        rect.min,
        Pos2::new(rect.right(), rect.top() + NODE_HEADER_HEIGHT * scale),
    );
    let response = ui
        .interact(
            rect,
            ui.make_persistent_id(("audio_node", &node.id.0)),
            Sense::click_and_drag(),
        )
        .on_hover_text(format!(
            "{} · {}\n{}",
            node.label,
            node_kind_label(&node.kind),
            node_description(graph, node)
        ));
    if response.dragged() && state.drag_node.as_ref() == Some(&node.id) {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    } else if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
    }
    let node_locked =
        graph.reaches_asr_sink(&node.id) && host_audio.translation_workflow_locked_by.is_some();
    response.context_menu(|ui| {
        ui.add_enabled_ui(!node_locked, |ui| {
            match &node.kind {
                AudioNodeKind::GameMicrophoneOutput { follow_tts, .. } => {
                    let mut mode = *follow_tts;
                    if ui
                        .checkbox(&mut mode, tr(language, "Follow TTS switch"))
                        .changed()
                    {
                        let mut next = node.clone();
                        if let AudioNodeKind::GameMicrophoneOutput { follow_tts, .. } =
                            &mut next.kind
                        {
                            *follow_tts = mode;
                        }
                        commands.push(CanvasCommand::UpdateNode(next));
                    }
                    ui.separator();
                }
                AudioNodeKind::Media { loop_playback, .. } => {
                    let mut looping = *loop_playback;
                    if ui
                        .checkbox(&mut looping, tr(language, "Loop playback"))
                        .changed()
                    {
                        let mut next = node.clone();
                        if let AudioNodeKind::Media { loop_playback, .. } = &mut next.kind {
                            *loop_playback = looping;
                        }
                        commands.push(CanvasCommand::UpdateNode(next));
                    }
                    if components::button(ui, tr(language, "Choose media…")).clicked() {
                        commands.push(CanvasCommand::ChooseMedia(node.id.clone()));
                        ui.close();
                    }
                    ui.separator();
                }
                AudioNodeKind::SystemAudio {
                    capture:
                        SystemAudioCapture::Endpoint {
                            device_id,
                            capture_policy,
                        },
                } => {
                    for (policy, label) in [
                        (
                            SystemCapturePolicy::SuppressDuringOwnTts,
                            tr(language, "Pause recognition during TTS"),
                        ),
                        (
                            SystemCapturePolicy::ExcludeOwnProcessAudio,
                            tr(language, "Exclude XRTranslate audio"),
                        ),
                        (
                            SystemCapturePolicy::AllEndpointAudio,
                            tr(language, "Capture all device audio"),
                        ),
                    ] {
                        if components::selectable_label(ui, *capture_policy == policy, label)
                            .clicked()
                            && *capture_policy != policy
                        {
                            commands.push(CanvasCommand::SetSystemAudioCapture {
                                node_id: node.id.clone(),
                                capture: SystemAudioCapture::Endpoint {
                                    device_id: device_id.clone(),
                                    capture_policy: policy,
                                },
                            });
                            ui.close();
                        }
                    }
                    ui.separator();
                }
                _ => {}
            }
            if !matches!(node.kind, AudioNodeKind::AsrTap) {
                let mut bypassed = node.bypassed;
                if ui.checkbox(&mut bypassed, tr(language, "Bypass")).changed() {
                    let mut next = node.clone();
                    next.bypassed = bypassed;
                    commands.push(CanvasCommand::UpdateNode(next));
                }
            }
            if components::button(ui, tr(language, "Delete")).clicked() {
                commands.push(CanvasCommand::RemoveNode(node.id.clone()));
                ui.close();
            }
        });
    });
    if response.clicked() {
        let extend = ui.input(|input| input.modifiers.shift || input.modifiers.ctrl);
        state.select_node(node.id.clone(), extend);
    }
    if response.drag_started() {
        begin_audio_node_drag(ui, &response, state, graph, &node.id);
    }
    if response.dragged() && state.drag_node.as_ref() == Some(&node.id) {
        state.update_node_drag(response.drag_delta());
    }
    if response.drag_stopped() && state.drag_node.as_ref() == Some(&node.id) {
        finish_audio_node_drag(graph, state, commands);
    }

    let selected = state.selected_nodes.contains(&node.id);
    let dragging = state.drag_origins.contains_key(&node.id);
    // Only highlight primary originating nodes for actionable warnings/errors;
    // never clutter pass-through nodes or informational hints with badges.
    let node_risks = risks
        .risks
        .iter()
        .filter(|risk| {
            matches!(
                risk.severity,
                RouteRiskSeverity::Blocking | RouteRiskSeverity::Warning
            ) && risk.node_ids.first() == Some(&node.id)
        })
        .collect::<Vec<_>>();
    let strongest_risk = node_risks
        .iter()
        .map(|risk| risk.severity)
        .min_by_key(|severity| match severity {
            RouteRiskSeverity::Blocking => 0,
            RouteRiskSeverity::Warning => 1,
            RouteRiskSeverity::Info => 2,
        });
    let palette = node_palette(&node.kind);
    let radius_u8 = (10.0 * scale).clamp(4.0, 12.0) as u8;
    let rounding = CornerRadius::same(radius_u8);
    if !node.bypassed || dragging {
        ui.painter().add(
            egui::epaint::Shadow {
                offset: [
                    0,
                    (if dragging { 5.0 } else { 2.0 } * scale).round() as i8,
                ],
                blur: (if dragging { 14.0 } else { 8.0 } * scale).clamp(2.0, 18.0) as u8,
                spread: 0,
                color: Color32::from_black_alpha(if dragging {
                    24
                } else if selected {
                    14
                } else {
                    8
                }),
            }
            .as_shape(rect, rounding),
        );
    }
    let card_fill = if node.bypassed {
        Color32::from_gray(246)
    } else {
        Color32::WHITE
    };
    ui.painter().rect_filled(rect, rounding, card_fill);
    // Subtle header divider & tiny category accent tick
    ui.painter().line_segment(
        [
            Pos2::new(rect.left() + 1.0, header.bottom()),
            Pos2::new(rect.right() - 1.0, header.bottom()),
        ],
        Stroke::new(1.0, Color32::from_gray(238)),
    );
    if !node.bypassed {
        ui.painter().line_segment(
            [
                Pos2::new(rect.left() + 11.0 * scale, header.bottom()),
                Pos2::new(rect.left() + 31.0 * scale, header.bottom()),
            ],
            Stroke::new(
                1.6 * scale,
                palette.accent.gamma_multiply(if selected { 0.95 } else { 0.65 }),
            ),
        );
    }
    let border_stroke = Stroke::new(
        if selected {
            1.8
        } else if strongest_risk.is_some() {
            1.4
        } else {
            1.0
        },
        if selected {
            LINK_SELECTED
        } else if let Some(severity) = strongest_risk {
            match severity {
                RouteRiskSeverity::Blocking => ERROR,
                RouteRiskSeverity::Warning => WARNING,
                RouteRiskSeverity::Info => Color32::from_gray(212),
            }
        } else if node.bypassed {
            Color32::from_gray(222)
        } else if response.hovered() {
            Color32::from_gray(184)
        } else {
            Color32::from_gray(214)
        },
    );
    ui.painter()
        .rect_stroke(rect, rounding, border_stroke, egui::epaint::StrokeKind::Inside);

    let base_title = if matches!(
        node.kind,
        AudioNodeKind::Processing {
            processor: AudioProcessor::NoiseGate { .. }
        }
    ) && node.label == "Noise gate"
    {
        tr(language, "Volume threshold").to_owned()
    } else {
        tr_dynamic(language, &node.label).into_owned()
    };
    let display_title = if node.bypassed {
        format!("{base_title} · {}", tr(language, "off"))
    } else {
        base_title
    };
    // Optional subtle right-aligned header readout (threshold dB on gate, live signal bar on sources, or warning glyph)
    let mut header_right = rect.right() - 11.0 * scale;
    if !node_risks.is_empty() {
        let warn_rect = Rect::from_center_size(
            Pos2::new(header_right - 6.0 * scale, header.center().y),
            Vec2::splat(16.0 * scale),
        );
        let warn_color = match strongest_risk.unwrap_or(RouteRiskSeverity::Warning) {
            RouteRiskSeverity::Blocking => ERROR,
            _ => WARNING,
        };
        ui.painter().text(
            warn_rect.center(),
            Align2::CENTER_CENTER,
            "⚠",
            FontId::proportional((11.5 * scale).clamp(8.5, 13.5)),
            warn_color,
        );
        ui.interact(
            warn_rect,
            ui.make_persistent_id(("audio_node_risks", &node.id.0)),
            Sense::hover(),
        )
        .on_hover_text(
            node_risks
                .iter()
                .map(|risk| risk.summary.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
        );
        header_right = warn_rect.left() - 4.0 * scale;
    } else if let AudioNodeKind::Processing {
        processor: AudioProcessor::NoiseGate { threshold_db },
    } = node.kind
    {
        let level = gate_input_level(graph, node, signal_levels);
        let open = level.is_some_and(|l| l > 0.0 && 20.0 * l.log10() > threshold_db);
        let text = format!("{threshold_db:.0} dB");
        let galley = ui.painter().layout_no_wrap(
            text,
            FontId::proportional((10.5 * scale).clamp(8.0, 12.5)),
            if open { SUCCESS } else { MUTED },
        );
        let pos = Pos2::new(header_right - galley.size().x, header.center().y - galley.size().y * 0.5);
        ui.painter().galley(pos, galley.clone(), if open { SUCCESS } else { MUTED });
        header_right = pos.x - 6.0 * scale;
    } else if !node.bypassed {
        let source_signal = match &node.kind {
            AudioNodeKind::Microphone { .. } => Some(signal_levels.microphone),
            AudioNodeKind::SystemAudio { .. } => Some(signal_levels.system_audio),
            AudioNodeKind::TextToSpeech => Some(signal_levels.tts),
            AudioNodeKind::Media { .. } => Some(signal_levels.media),
            _ => None,
        };
        if let Some(sig) = source_signal.filter(|&s| s > 0.012) {
            let meter_w = 24.0 * scale;
            let meter_h = 4.0 * scale;
            let meter_rect = Rect::from_min_size(
                Pos2::new(header_right - meter_w, header.center().y - meter_h * 0.5),
                Vec2::new(meter_w, meter_h),
            );
            ui.painter()
                .rect_filled(meter_rect, 2.0 * scale, Color32::from_gray(236));
            let fill_w = meter_w * (sig.sqrt() * 1.35).clamp(0.08, 1.0);
            ui.painter().rect_filled(
                Rect::from_min_size(meter_rect.min, Vec2::new(fill_w, meter_h)),
                2.0 * scale,
                Color32::from_rgb(72, 164, 122),
            );
            header_right = meter_rect.left() - 6.0 * scale;
        }
    }

    paint_node_line(
        ui,
        Rect::from_min_max(
            Pos2::new(rect.left() + 11.0 * scale, rect.top() + 8.0 * scale),
            Pos2::new(header_right.max(rect.left() + 28.0 * scale), header.bottom()),
        ),
        &display_title,
        FontId::proportional((12.2 * scale).clamp(8.0, 14.5)),
        if node.bypassed { MUTED } else { INK },
    );

    let compact_summary = match &node.kind {
        AudioNodeKind::AsrTap => Some(
            current_asr_input_mode(graph)
                .map_or_else(|| tr(language, "off").to_owned(), |mode| tr_dynamic(language, mode.label()).into_owned()),
        ),
        AudioNodeKind::Processing {
            processor: AudioProcessor::NoiseGate { .. },
        } => None,
        AudioNodeKind::Processing { .. } if scale < CONTROL_MIN_ZOOM => {
            Some(node_description(graph, node))
        }
        AudioNodeKind::Processing { .. } => None,
        _ if scale < CONTROL_MIN_ZOOM
            && (device_role(&node.kind).is_some()
                || matches!(node.kind, AudioNodeKind::SystemAudio { .. })) =>
        {
            Some(device_selection_text(&node.kind, host_audio, language))
        }
        _ => None,
    };
    if let Some(summary) = compact_summary {
        let body_top = header.bottom();
        paint_node_line(
            ui,
            Rect::from_min_max(
                Pos2::new(rect.left() + 12.0 * scale, body_top + (rect.bottom() - body_top) * 0.5 - 8.0 * scale),
                Pos2::new(rect.right() - 12.0 * scale, rect.bottom() - 6.0 * scale),
            ),
            &summary,
            FontId::proportional((11.5 * scale).clamp(8.0, 13.5)),
            if matches!(node.kind, AudioNodeKind::AsrTap) && current_asr_input_mode(graph).is_some() {
                SUCCESS
            } else {
                MUTED
            },
        );
    }

    render_node_control(
        graph,
        node,
        host_audio,
        signal_levels,
        rect,
        ui,
        state,
        commands,
        language,
    );
    for port in input_ports(graph, node) {
        render_port(
            graph, node, &port, false, rect, ui, state, host_audio, commands, language,
        );
    }
    for port in output_ports(node) {
        render_port(
            graph, node, &port, true, rect, ui, state, host_audio, commands, language,
        );
    }
}

fn gate_input_level(
    graph: &AudioGraph,
    gate: &AudioNode,
    levels: &AudioStudioSignalLevels,
) -> Option<f32> {
    graph
        .links
        .iter()
        .filter(|link| link.enabled && link.to.node_id == gate.id)
        .find_map(|link| graph.node(&link.from.node_id))
        .and_then(|source| match &source.kind {
            AudioNodeKind::Microphone { .. } => levels.microphone_input,
            AudioNodeKind::SystemAudio { .. } => levels.system_audio_input,
            AudioNodeKind::TextToSpeech => levels.tts_input,
            AudioNodeKind::Media { .. } => levels.media_input,
            _ => None,
        })
}

#[allow(clippy::too_many_arguments)]
fn render_gate_bar(
    ui: &mut egui::Ui,
    id: egui::Id,
    rect: Rect,
    scale: f32,
    level: Option<f32>,
    threshold_db: &mut f32,
    enabled: bool,
) -> bool {
    let left = rect.left() + 13.0 * scale;
    let right = rect.right() - 13.0 * scale;
    let center_y = rect.top() + (NODE_HEADER_HEIGHT + 19.0) * scale;
    let track_h = (6.0 * scale).clamp(4.0, 8.0);
    let track = Rect::from_min_max(
        Pos2::new(left, center_y - track_h * 0.5),
        Pos2::new(right, center_y + track_h * 0.5),
    );
    let hit = Rect::from_min_max(
        Pos2::new(left - 4.0 * scale, center_y - 12.0 * scale),
        Pos2::new(right + 4.0 * scale, center_y + 12.0 * scale),
    );
    let mut changed = false;
    let response = ui
        .interact(
            hit,
            id,
            if enabled {
                Sense::click_and_drag()
            } else {
                Sense::hover()
            },
        )
        .on_hover_text(
            "Audio above the threshold opens the path · Drag or scroll to adjust · Double-click to reset (−45 dB)",
        );
    if enabled {
        if response.double_clicked() {
            *threshold_db = -45.0;
            changed = true;
        } else if (response.clicked() || response.dragged())
            && let Some(pos) = response.interact_pointer_pos()
        {
            let t = ((pos.x - track.left()) / track.width().max(1.0)).clamp(0.0, 1.0);
            let next = (-80.0 + t * 80.0).round();
            if (next - *threshold_db).abs() >= 0.5 {
                *threshold_db = next;
                changed = true;
            }
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        } else if response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            let wheel = ui.input(|i| {
                i.raw
                    .events
                    .iter()
                    .filter_map(|e| match e {
                        egui::Event::MouseWheel { delta, .. } if delta.y != 0.0 => {
                            Some(delta.y.signum())
                        }
                        _ => None,
                    })
                    .sum::<f32>()
            });
            if wheel != 0.0 {
                *threshold_db = (*threshold_db + wheel).clamp(-80.0, 0.0);
                changed = true;
            }
        }
    }

    let db = level.map(|lvl| if lvl > 0.0 { 20.0 * lvl.log10() } else { -80.0 });
    ui.painter()
        .rect_filled(track, track_h * 0.5, Color32::from_gray(236));
    if let Some(db) = db {
        let fill_x = track.left() + track.width() * ((db + 80.0) / 80.0).clamp(0.0, 1.0);
        if fill_x > track.left() + 0.5 {
            ui.painter().rect_filled(
                Rect::from_min_max(track.min, Pos2::new(fill_x, track.bottom())),
                track_h * 0.5,
                if db > *threshold_db {
                    Color32::from_rgb(72, 164, 122)
                } else {
                    Color32::from_rgb(132, 164, 208)
                },
            );
        }
    }
    let handle_x = track.left() + track.width() * ((*threshold_db + 80.0) / 80.0).clamp(0.0, 1.0);
    let handle = Rect::from_center_size(
        Pos2::new(handle_x, center_y),
        Vec2::new((5.5 * scale).clamp(4.0, 7.0), (15.0 * scale).clamp(10.0, 18.0)),
    );
    let active = response.hovered() || response.dragged();
    ui.painter()
        .rect_filled(handle, 3.0 * scale, Color32::WHITE);
    ui.painter().rect_stroke(
        handle,
        3.0 * scale,
        Stroke::new(
            1.4 * scale,
            if active { LINK_SELECTED } else { INK },
        ),
        egui::epaint::StrokeKind::Outside,
    );
    changed
}

#[allow(clippy::too_many_arguments)]
fn studio_slider(
    ui: &mut egui::Ui,
    id: egui::Id,
    row_rect: Rect,
    scale: f32,
    label: &str,
    value: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    default_value: f32,
    step: f32,
    formatted: &str,
    enabled: bool,
) -> bool {
    let min = *range.start();
    let max = *range.end();
    let span = (max - min).max(0.0001);
    let track_y = row_rect.bottom() - 5.5 * scale;
    let track_h = (4.8 * scale).clamp(3.2, 6.0);
    let track = Rect::from_min_max(
        Pos2::new(row_rect.left(), track_y - track_h * 0.5),
        Pos2::new(row_rect.right(), track_y + track_h * 0.5),
    );
    let hit = Rect::from_min_max(
        Pos2::new(row_rect.left() - 3.0 * scale, track_y - 8.0 * scale),
        Pos2::new(row_rect.right() + 3.0 * scale, track_y + 8.0 * scale),
    );
    let response = ui.interact(
        hit,
        id,
        if enabled {
            Sense::click_and_drag()
        } else {
            Sense::hover()
        },
    );
    let mut changed = false;
    if enabled {
        if response.double_clicked() {
            *value = default_value;
            changed = true;
        } else if (response.clicked() || response.dragged())
            && let Some(pos) = response.interact_pointer_pos()
        {
            let t = ((pos.x - track.left()) / track.width().max(1.0)).clamp(0.0, 1.0);
            let raw = min + t * span;
            let snapped = ((raw / step).round() * step).clamp(min, max);
            if (snapped - *value).abs() >= step * 0.4 {
                *value = snapped;
                changed = true;
            }
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        } else if response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            let wheel = ui.input(|i| {
                i.raw
                    .events
                    .iter()
                    .filter_map(|e| match e {
                        egui::Event::MouseWheel { delta, .. } if delta.y != 0.0 => {
                            Some(delta.y.signum())
                        }
                        _ => None,
                    })
                    .sum::<f32>()
            });
            if wheel != 0.0 {
                *value = (*value + wheel * step).clamp(min, max);
                changed = true;
            }
        }
    }
    let font = FontId::proportional((10.5 * scale).clamp(8.0, 12.0));
    let label_y = row_rect.top() + 5.5 * scale;
    ui.painter().text(
        Pos2::new(row_rect.left(), label_y),
        Align2::LEFT_CENTER,
        label,
        font.clone(),
        MUTED,
    );
    ui.painter().text(
        Pos2::new(row_rect.right(), label_y),
        Align2::RIGHT_CENTER,
        formatted,
        font,
        if enabled { INK } else { MUTED },
    );
    ui.painter()
        .rect_filled(track, track_h * 0.5, Color32::from_gray(236));
    let frac = ((*value - min) / span).clamp(0.0, 1.0);
    let thumb_x = track.left() + track.width() * frac;
    if thumb_x > track.left() + 0.5 {
        ui.painter().rect_filled(
            Rect::from_min_max(track.min, Pos2::new(thumb_x, track.bottom())),
            track_h * 0.5,
            LINK_SELECTED.gamma_multiply(if enabled { 0.72 } else { 0.35 }),
        );
    }
    let active = response.hovered() || response.dragged();
    let thumb_r = (if active { 5.4 } else { 4.6 } * scale).clamp(3.2, 6.5);
    ui.painter()
        .circle_filled(Pos2::new(thumb_x, track_y), thumb_r, Color32::WHITE);
    ui.painter().circle_stroke(
        Pos2::new(thumb_x, track_y),
        thumb_r,
        Stroke::new(
            1.3 * scale,
            if active {
                LINK_SELECTED
            } else {
                Color32::from_gray(120)
            },
        ),
    );
    changed
}

fn paint_node_line(ui: &egui::Ui, rect: Rect, text: &str, font: FontId, color: Color32) {
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, color, rect.width());
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    let galley = ui.painter().layout_job(job);
    ui.painter()
        .with_clip_rect(rect)
        .galley(rect.min, galley, color);
}

fn device_role(kind: &AudioNodeKind) -> Option<AudioDeviceRole> {
    match kind {
        AudioNodeKind::Microphone { .. } => Some(AudioDeviceRole::MicrophoneCapture),
        AudioNodeKind::MonitorOutput { .. } => Some(AudioDeviceRole::MonitorRender),
        AudioNodeKind::GameMicrophoneOutput { .. } => Some(AudioDeviceRole::GameMicrophoneSink),
        _ => None,
    }
}

fn automatic_device_text(
    role: AudioDeviceRole,
    host: &HostAudioSnapshot,
    language: crate::i18n::UiLanguage,
) -> String {
    if role != AudioDeviceRole::GameMicrophoneSink {
        return tr(language, "System default").into();
    }
    if let Some(device) = host.automatic_device(role) {
        return format!("{} · {}", tr(language, "Automatic"), device.name);
    }
    if host.devices.iter().any(|device| device.role == role) {
        tr(language, "Select virtual mic feed output").into()
    } else {
        tr(language, "No virtual mic feed output found").into()
    }
}

fn device_selection_text(
    kind: &AudioNodeKind,
    host: &HostAudioSnapshot,
    language: crate::i18n::UiLanguage,
) -> String {
    let devices = &host.devices;
    if let AudioNodeKind::SystemAudio { capture } = kind {
        return match capture {
            SystemAudioCapture::Endpoint { device_id, .. } => device_id
                .as_ref()
                .and_then(|selected| {
                    devices.iter().find(|device| {
                        device.role == AudioDeviceRole::SystemAudioCapture && &device.id == selected
                    })
                })
                .map(|device| format!("Endpoint · {}", device.name))
                .unwrap_or_else(|| "Endpoint · System default".into()),
            SystemAudioCapture::Application { application, .. } => {
                application.as_ref().map_or_else(
                    || "App · Select an application".into(),
                    |application| format!("App · {}", application_display_name(application, host)),
                )
            }
        };
    }
    let Some(role) = device_role(kind) else {
        return String::new();
    };
    let candidates = devices
        .iter()
        .filter(|device| device.role == role && !device.id.0.trim().is_empty())
        .collect::<Vec<_>>();
    if let Some(selected) = kind.selected_device()
        && let Some(device) = candidates.iter().find(|device| &device.id == selected)
    {
        return device.name.clone();
    }
    automatic_device_text(role, host, language)
}

fn application_display_name<'a>(
    selection: &'a ApplicationSelection,
    host: &'a HostAudioSnapshot,
) -> &'a str {
    host.applications
        .iter()
        .find(|candidate| candidate.id == selection.id)
        .map_or(&selection.display_name, |candidate| &candidate.display_name)
}

fn node_body_row(rect: Rect, scale: f32, top_offset: f32, height: f32) -> Rect {
    let top = rect.top() + (NODE_HEADER_HEIGHT + top_offset) * scale;
    Rect::from_min_max(
        Pos2::new(rect.left() + 11.0 * scale, top),
        Pos2::new(rect.right() - 11.0 * scale, top + height * scale),
    )
}

#[allow(clippy::too_many_arguments)]
fn render_node_control(
    graph: &AudioGraph,
    node: &AudioNode,
    host_audio: &HostAudioSnapshot,
    signal_levels: &AudioStudioSignalLevels,
    rect: Rect,
    ui: &mut egui::Ui,
    state: &AudioStudioCanvasState,
    commands: &mut Vec<CanvasCommand>,
    language: crate::i18n::UiLanguage,
) {
    let scale = state.canvas.zoom;
    let is_asr_node = graph.reaches_asr_sink(&node.id);
    let locked_by = if is_asr_node {
        host_audio.translation_workflow_locked_by.as_deref()
    } else {
        None
    };
    if let AudioNodeKind::Processing {
        processor: AudioProcessor::NoiseGate { threshold_db },
    } = node.kind
    {
        let mut threshold = threshold_db;
        if render_gate_bar(
            ui,
            ui.make_persistent_id(("audio_gate_bar", &node.id.0)),
            rect,
            scale,
            gate_input_level(graph, node, signal_levels),
            &mut threshold,
            locked_by.is_none() && !node.bypassed,
        ) {
            commands.push(CanvasCommand::SetNoiseGateThreshold {
                node_id: node.id.clone(),
                threshold_db: threshold,
            });
        }
        return;
    }
    if scale < CONTROL_MIN_ZOOM {
        return;
    }
    let devices = &host_audio.devices;
    if let AudioNodeKind::Processing {
        processor:
            AudioProcessor::Compressor {
                threshold_db,
                ratio,
            },
    } = node.kind
    {
        let mut thresh = threshold_db;
        let mut rat = ratio;
        let mut changed = false;
        let fmt_thresh = format!("{thresh:.0} dB");
        changed |= studio_slider(
            ui,
            ui.make_persistent_id(("audio_comp_thresh", &node.id.0)),
            node_body_row(rect, scale, 8.0, 26.0),
            scale,
            tr(language, "Trigger"),
            &mut thresh,
            -60.0..=0.0,
            -18.0,
            1.0,
            &fmt_thresh,
            locked_by.is_none() && !node.bypassed,
        );
        let fmt_rat = format!("{rat:.1}:1");
        changed |= studio_slider(
            ui,
            ui.make_persistent_id(("audio_comp_ratio", &node.id.0)),
            node_body_row(rect, scale, 38.0, 26.0),
            scale,
            tr(language, "Ratio"),
            &mut rat,
            1.0..=20.0,
            3.0,
            0.5,
            &fmt_rat,
            locked_by.is_none() && !node.bypassed,
        );
        if changed {
            let mut next = node.clone();
            next.kind = AudioNodeKind::Processing {
                processor: AudioProcessor::Compressor {
                    threshold_db: thresh,
                    ratio: rat,
                },
            };
            commands.push(CanvasCommand::UpdateNode(next));
        }
    } else if let AudioNodeKind::Processing {
        processor: AudioProcessor::Limiter { ceiling_db },
    } = node.kind
    {
        let mut ceiling = ceiling_db;
        let fmt = format!("{ceiling:.1} dB");
        if studio_slider(
            ui,
            ui.make_persistent_id(("audio_limiter", &node.id.0)),
            node_body_row(rect, scale, 8.0, 26.0),
            scale,
            tr(language, "Ceiling"),
            &mut ceiling,
            -24.0..=0.0,
            -1.0,
            0.5,
            &fmt,
            locked_by.is_none() && !node.bypassed,
        ) {
            let mut next = node.clone();
            next.kind = AudioNodeKind::Processing {
                processor: AudioProcessor::Limiter {
                    ceiling_db: ceiling,
                },
            };
            commands.push(CanvasCommand::UpdateNode(next));
        }
    } else if let AudioNodeKind::Processing {
        processor: AudioProcessor::Ducker { attenuation_db },
    } = node.kind
    {
        let mut duck = attenuation_db;
        let fmt = format!("{duck:.0} dB");
        if studio_slider(
            ui,
            ui.make_persistent_id(("audio_ducker", &node.id.0)),
            node_body_row(rect, scale, 7.0, 26.0),
            scale,
            tr(language, "Duck"),
            &mut duck,
            -40.0..=0.0,
            -14.0,
            1.0,
            &fmt,
            locked_by.is_none() && !node.bypassed,
        ) {
            let mut next = node.clone();
            next.kind = AudioNodeKind::Processing {
                processor: AudioProcessor::Ducker {
                    attenuation_db: duck,
                },
            };
            commands.push(CanvasCommand::UpdateNode(next));
        }
    } else if matches!(node.kind, AudioNodeKind::SystemAudio { .. }) {
        let mut child =
            ui.new_child(egui::UiBuilder::new().id_salt(("audio_node_control", &node.id.0)));
        child.add_enabled_ui(locked_by.is_none() && !node.bypassed, |ui| {
            render_system_audio_control(node, host_audio, rect, ui, scale, commands, language);
        });
    } else if let Some(role) = device_role(&node.kind) {
        let candidates = devices
            .iter()
            .filter(|device| device.role == role && !device.id.0.trim().is_empty())
            .collect::<Vec<_>>();
        let selected = node
            .kind
            .selected_device()
            .cloned()
            .filter(|id| candidates.iter().any(|device| &device.id == id));
        let selected_text = device_selection_text(&node.kind, host_audio, language);
        let control_rect = node_body_row(rect, scale, 9.0, 28.0);
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .id_salt(("audio_node_control", &node.id.0))
                .max_rect(control_rect)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        child.add_enabled_ui(locked_by.is_none() && !node.bypassed, |child| {
            crate::ui::components::combobox_ui_with_width(
                child,
                ("audio_device", &node.id.0),
                &selected_text,
                Some(control_rect.width()),
                |ui| {
                    let automatic_label = automatic_device_text(role, host_audio, language);
                    if components::selectable_label(ui, selected.is_none(), automatic_label)
                        .clicked()
                    {
                        commands.push(CanvasCommand::SetNodeDevice {
                            node_id: node.id.clone(),
                            device_id: None,
                        });
                        if role == AudioDeviceRole::GameMicrophoneSink
                            && !matches!(candidates.as_slice(), [device] if device.voicemeeter_strip_index.is_some())
                        {
                            commands.push(CanvasCommand::SetNodeVoiceMeeterBus {
                                node_id: node.id.clone(),
                                bus: None,
                            });
                        }
                    }
                    for device in candidates {
                        let label = if device.is_default {
                            format!("{} · default", device.name)
                        } else {
                            device.name.clone()
                        };
                        if components::selectable_label(ui, selected.as_ref() == Some(&device.id), label)
                            .clicked()
                        {
                            commands.push(CanvasCommand::SetNodeDevice {
                                node_id: node.id.clone(),
                                device_id: Some(device.id.clone()),
                            });
                            if role == AudioDeviceRole::GameMicrophoneSink
                                && device.voicemeeter_strip_index.is_none()
                            {
                                commands.push(CanvasCommand::SetNodeVoiceMeeterBus {
                                    node_id: node.id.clone(),
                                    bus: None,
                                });
                            }
                        }
                    }
                });
        });
        if let Some(target) = voicemeeter_target(node, host_audio) {
            render_voicemeeter_bus_control(node, target, rect, ui, scale, commands);
        }
    } else if matches!(node.kind, AudioNodeKind::Media { .. }) {
        let button_rect = node_body_row(rect, scale, 9.0, 28.0);
        let response = ui.put(
            button_rect,
            egui::Button::new(tr(language, "Choose media…")),
        );
        if response.clicked() {
            commands.push(CanvasCommand::ChooseMedia(node.id.clone()));
        }
    } else if matches!(node.kind, AudioNodeKind::TextToSpeech) {
        let text_id = ui.make_persistent_id(("audio_tts_text", &node.id.0));
        let mut text = ui
            .ctx()
            .data_mut(|data| data.get_temp::<String>(text_id).unwrap_or_default());
        let row_rect = node_body_row(rect, scale, 9.0, 28.0);
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .id_salt(("audio_node_control", &node.id.0))
                .max_rect(row_rect)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        let edit = crate::ui::components::text_edit_ui(
            &mut child,
            ("audio_speak_into_route", &node.id.0),
            egui::TextEdit::singleline(&mut text)
                .hint_text(tr(language, "Speak into route…"))
                .desired_width((row_rect.width() - 34.0 * scale).max(40.0)),
        );
        let enter_send = edit.lost_focus()
            && child.input(|input| input.key_pressed(egui::Key::Enter))
            && !text.trim().is_empty();
        let send = child
            .add_enabled(!text.trim().is_empty(), egui::Button::new("↵"))
            .on_hover_text(tr(language, "Send"))
            .clicked()
            || enter_send;
        if send {
            commands.push(CanvasCommand::EnqueueTts {
                node_id: node.id.clone(),
                text: text.trim().to_owned(),
            });
            text.clear();
        }
        ui.ctx().data_mut(|data| data.insert_temp(text_id, text));
    }
}

fn render_system_audio_control(
    node: &AudioNode,
    host_audio: &HostAudioSnapshot,
    rect: Rect,
    ui: &mut egui::Ui,
    scale: f32,
    commands: &mut Vec<CanvasCommand>,
    language: crate::i18n::UiLanguage,
) {
    let AudioNodeKind::SystemAudio { capture } = &node.kind else {
        return;
    };
    let mode_rect = node_body_row(rect, scale, 7.0, 22.0);
    let source_rect = node_body_row(rect, scale, 35.0, 28.0);
    let endpoint_mode = matches!(capture, SystemAudioCapture::Endpoint { .. });
    let track_r = (6.0 * scale).clamp(3.0, 7.0);
    ui.painter()
        .rect_filled(mode_rect, track_r, Color32::from_gray(241));
    let half_w = mode_rect.width() * 0.5;
    for (idx, is_endpoint, label, tip) in [
        (
            0usize,
            true,
            tr(language, "Device"),
            "Captures every application playing on the selected output device",
        ),
        (
            1usize,
            false,
            tr(language, "App"),
            "Captures only the selected application and its child processes",
        ),
    ] {
        let seg_rect = Rect::from_min_size(
            Pos2::new(mode_rect.left() + idx as f32 * half_w, mode_rect.top()),
            Vec2::new(half_w, mode_rect.height()),
        )
        .shrink(1.5 * scale);
        let active = endpoint_mode == is_endpoint;
        let resp = ui
            .interact(
                seg_rect,
                ui.make_persistent_id(("sys_mode_seg", &node.id.0, idx)),
                Sense::click(),
            )
            .on_hover_text(tip);
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if active {
            ui.painter()
                .rect_filled(seg_rect, (5.0 * scale).clamp(2.5, 6.0), Color32::WHITE);
            ui.painter().rect_stroke(
                seg_rect,
                (5.0 * scale).clamp(2.5, 6.0),
                Stroke::new(0.8, Color32::from_gray(218)),
                egui::epaint::StrokeKind::Inside,
            );
        }
        ui.painter().text(
            seg_rect.center(),
            Align2::CENTER_CENTER,
            label,
            FontId::proportional((10.5 * scale).clamp(8.0, 12.0)),
            if active { INK } else { MUTED },
        );
        if resp.clicked() && !active {
            commands.push(CanvasCommand::SetSystemAudioCapture {
                node_id: node.id.clone(),
                capture: if is_endpoint {
                    SystemAudioCapture::Endpoint {
                        device_id: None,
                        capture_policy: SystemCapturePolicy::SuppressDuringOwnTts,
                    }
                } else {
                    SystemAudioCapture::Application {
                        application: None,
                        resolved_process_id: None,
                    }
                },
            });
        }
    }

    let mut source_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(source_rect)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    match capture {
        SystemAudioCapture::Endpoint {
            device_id,
            capture_policy,
        } => {
            let candidates = host_audio
                .devices
                .iter()
                .filter(|device| {
                    device.role == AudioDeviceRole::SystemAudioCapture
                        && !device.id.0.trim().is_empty()
                })
                .collect::<Vec<_>>();
            let selected_text = device_id
                .as_ref()
                .and_then(|selected| candidates.iter().find(|device| &device.id == selected))
                .map(|device| device.name.clone())
                .unwrap_or_else(|| "System default".into());
            crate::ui::components::combobox_ui_with_width(
                &mut source_ui,
                ("system_audio_endpoint", &node.id.0),
                selected_text,
                Some(source_rect.width()),
                |ui| {
                    if components::selectable_label(ui, device_id.is_none(), "System default")
                        .clicked()
                    {
                        commands.push(CanvasCommand::SetSystemAudioCapture {
                            node_id: node.id.clone(),
                            capture: SystemAudioCapture::Endpoint {
                                device_id: None,
                                capture_policy: *capture_policy,
                            },
                        });
                    }
                    for device in candidates {
                        let label = if device.is_default {
                            format!("{} · default", device.name)
                        } else {
                            device.name.clone()
                        };
                        if components::selectable_label(
                            ui,
                            device_id.as_ref() == Some(&device.id),
                            label,
                        )
                        .clicked()
                        {
                            commands.push(CanvasCommand::SetSystemAudioCapture {
                                node_id: node.id.clone(),
                                capture: SystemAudioCapture::Endpoint {
                                    device_id: Some(device.id.clone()),
                                    capture_policy: *capture_policy,
                                },
                            });
                        }
                    }
                },
            );
        }
        SystemAudioCapture::Application { application, .. } => {
            let selected_text = application
                .as_ref()
                .map(|application| application_display_name(application, host_audio))
                .unwrap_or("Select an application…");
            let combo = crate::ui::components::combobox_ui_with_width(
                &mut source_ui,
                ("system_audio_application", &node.id.0),
                selected_text,
                Some(source_rect.width()),
                |ui| {
                    if host_audio.applications.is_empty() {
                        ui.label("No application audio sessions found · refreshed on access");
                    }
                    for candidate in &host_audio.applications {
                        let label = if candidate.active {
                            format!("{} · playing", candidate.display_name)
                        } else {
                            candidate.display_name.clone()
                        };
                        let selected = application
                            .as_ref()
                            .is_some_and(|application| application.id == candidate.id);
                        if components::selectable_label(ui, selected, label).clicked() {
                            commands.push(CanvasCommand::SetSystemAudioCapture {
                                node_id: node.id.clone(),
                                capture: SystemAudioCapture::Application {
                                    application: Some(ApplicationSelection {
                                        id: candidate.id.clone(),
                                        display_name: candidate.display_name.clone(),
                                    }),
                                    resolved_process_id: None,
                                },
                            });
                        }
                    }
                    if let Some(selection) = application
                        && !host_audio
                            .applications
                            .iter()
                            .any(|candidate| candidate.id == selection.id)
                    {
                        ui.separator();
                        ui.label(format!("{} · not running", selection.display_name));
                    }
                },
            );
            if combo.response.clicked() {
                commands.push(CanvasCommand::DiscoverApplications);
            }
        }
    }
}

fn render_voicemeeter_bus_control(
    node: &AudioNode,
    target: VoiceMeeterTarget<'_>,
    rect: Rect,
    ui: &mut egui::Ui,
    scale: f32,
    commands: &mut Vec<CanvasCommand>,
) {
    let selected_bus = selected_voicemeeter_bus(node);
    let target_rect = node_body_row(rect, scale, 42.0, 24.0);
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(target_rect)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    child.label(
        RichText::new("Bus")
            .font(FontId::proportional((9.5 * scale).clamp(7.5, 11.0)))
            .color(MUTED),
    );
    for bus in [VoiceMeeterBus::B1, VoiceMeeterBus::B2, VoiceMeeterBus::B3] {
        if !target.snapshot.supports_bus(bus) {
            continue;
        }
        if child
            .selectable_label(selected_bus == bus, bus.label())
            .on_hover_text(format!(
                "XRTranslate mix → {}",
                paired_recording_device(bus)
            ))
            .clicked()
        {
            commands.push(CanvasCommand::SetNodeVoiceMeeterBus {
                node_id: node.id.clone(),
                bus: Some(bus),
            });
        }
    }
    let hint_y = rect.top() + (NODE_HEADER_HEIGHT + 70.0) * scale;
    paint_node_line(
        ui,
        Rect::from_min_max(
            Pos2::new(rect.left() + 11.0 * scale, hint_y),
            Pos2::new(rect.right() - 11.0 * scale, rect.bottom() - 4.0 * scale),
        ),
        paired_recording_device(selected_bus),
        FontId::proportional((9.8 * scale).clamp(7.5, 11.5)),
        if target.snapshot.running {
            MUTED
        } else {
            WARNING
        },
    );
    let input_name = target
        .device
        .voicemeeter_strip_index
        .and_then(|strip| {
            target
                .snapshot
                .inputs
                .iter()
                .find(|input| input.strip_index == strip)
                .map(|input| input.name.as_str())
        })
        .unwrap_or(target.device.name.as_str());
    ui.interact(
        Rect::from_min_max(
            Pos2::new(rect.left() + 10.0 * scale, hint_y - 2.0 * scale),
            Pos2::new(rect.right() - 10.0 * scale, rect.bottom() - 4.0 * scale),
        ),
        ui.make_persistent_id(("voicemeeter_pairing", &node.id.0)),
        Sense::hover(),
    )
    .on_hover_text(format!("XRTranslate output: {input_name}"));
}

fn mixer_channel_label<'a>(graph: &'a AudioGraph, mut current_id: &'a NodeId) -> &'a str {
    for _ in 0..4 {
        let Some(node) = graph.node(current_id) else {
            break;
        };
        if matches!(node.kind, AudioNodeKind::Processing { .. }) {
            if let Some(upstream) = graph
                .links
                .iter()
                .find(|l| l.to.node_id == *current_id && l.to.port_id.0 != PortId::SIDECHAIN)
            {
                current_id = &upstream.from.node_id;
                continue;
            }
        }
        return node.label.as_str();
    }
    graph
        .node(current_id)
        .map_or("Input", |node| node.label.as_str())
}

#[allow(clippy::too_many_arguments)]
fn render_port(
    graph: &AudioGraph,
    node: &AudioNode,
    port: &PortId,
    output: bool,
    node_rect: Rect,
    ui: &mut egui::Ui,
    state: &mut AudioStudioCanvasState,
    host_audio: &HostAudioSnapshot,
    commands: &mut Vec<CanvasCommand>,
    language: crate::i18n::UiLanguage,
) {
    let scale = state.canvas.zoom;
    let center = port_position(graph, node, node_rect, port, output, scale);
    let base_r = if is_gain_node(node) {
        3.4
    } else {
        PORT_RADIUS
    };
    let radius = (base_r * scale).clamp(3.0, 6.5);
    let endpoint = GraphEndpoint {
        node_id: node.id.clone(),
        port_id: port.clone(),
    };
    let response = ui
        .interact(
            Rect::from_center_size(center, Vec2::splat((18.0 * scale).clamp(14.0, 22.0))),
            ui.make_persistent_id(("audio_port", &node.id.0, &port.0, output)),
            Sense::click_and_drag(),
        )
        .on_hover_text(if output {
            "Drag audio output to an input"
        } else {
            "Drag to connect; drag an existing input to rewire it"
        });
    let commit = if output {
        state.interact_output_port(&response, endpoint.clone())
    } else {
        let connected = graph
            .links
            .iter()
            .find(|link| link.to == endpoint)
            .map(|link| (link.from.clone(), link.id.clone()));
        state.interact_input_port(&response, endpoint.clone(), connected)
    };
    if let Some(commit) = commit {
        commands.push(CanvasCommand::CommitWire(commit));
    }

    let connected_link = (!output)
        .then(|| graph.links.iter().find(|link| link.to == endpoint))
        .flatten();
    let has_any_connection = if output {
        graph.links.iter().any(|link| link.from == endpoint)
    } else {
        connected_link.is_some()
    };
    let compatible_target = if let Some(from) = &state.wire_from {
        !output && from.node_id != node.id && node.kind.accepts_input(port)
    } else if let Some(to) = &state.wire_from_input {
        output && to.node_id != node.id && node.kind.provides_output(port)
    } else {
        false
    };
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let color = if connected_link.is_some_and(|link| !link.enabled) {
        LINK_INACTIVE
    } else {
        port_color(port, output)
    };
    if compatible_target || response.hovered() {
        ui.painter().circle_stroke(
            center,
            radius + 3.2 * scale,
            Stroke::new(
                1.4,
                if compatible_target {
                    LINK_SELECTED.gamma_multiply(if response.hovered() { 0.9 } else { 0.55 })
                } else {
                    color.gamma_multiply(0.75)
                },
            ),
        );
    }
    let draw_r = if response.hovered() {
        radius + 0.8
    } else {
        radius
    };
    if has_any_connection && !connected_link.is_some_and(|link| !link.enabled) {
        ui.painter()
            .circle_filled(center, draw_r + 1.2, Color32::WHITE);
        ui.painter().circle_filled(center, draw_r, color);
    } else {
        ui.painter().circle_filled(center, draw_r, Color32::WHITE);
        ui.painter()
            .circle_stroke(center, draw_r, Stroke::new(1.5, color));
    }
    if is_gain_node(node) {
        return;
    }

    // Minimalist port labeling:
    // - Standard In/Out ports need no redundant text (left = In, right = Out).
    // - Sidechain input shows a subtle Sidechain caption.
    // - Mixer inputs render compact clickable channel pills instead of bulky switches.
    if !output && port.0 == PortId::SIDECHAIN {
        let font = FontId::proportional((9.5 * scale).clamp(7.5, 11.0));
        ui.painter().text(
            Pos2::new(center.x + 9.0 * scale, center.y),
            Align2::LEFT_CENTER,
            "Sidechain",
            font,
            SIDECHAIN_PORT,
        );
        return;
    }

    if !output
        && matches!(node.kind, AudioNodeKind::Mixer)
        && let Some(link) = connected_link
        && scale >= CONTROL_MIN_ZOOM
    {
        let pill_rect = Rect::from_min_max(
            Pos2::new(node_rect.left() + 10.0 * scale, center.y - 10.0 * scale),
            Pos2::new(node_rect.right() - 10.0 * scale, center.y + 10.0 * scale),
        );
        let is_asr_link = graph.is_asr_pipeline_link(link);
        let locked_by = if is_asr_link {
            host_audio.translation_workflow_locked_by.as_deref()
        } else {
            None
        };
        let channel_resp = ui.interact(
            pill_rect,
            ui.make_persistent_id(("mixer_channel_pill", &link.id.0)),
            if locked_by.is_none() {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        if channel_resp.hovered() && locked_by.is_none() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        let pill_r = (5.5 * scale).clamp(3.0, 7.0);
        let (fill, stroke, text_col) = if link.enabled {
            (
                if channel_resp.hovered() {
                    Color32::from_rgb(232, 241, 253)
                } else {
                    Color32::from_rgb(241, 246, 253)
                },
                Color32::from_rgb(194, 214, 242),
                INK,
            )
        } else {
            (
                if channel_resp.hovered() {
                    Color32::from_gray(241)
                } else {
                    Color32::from_gray(247)
                },
                Color32::from_gray(228),
                MUTED,
            )
        };
        ui.painter().rect_filled(pill_rect, pill_r, fill);
        ui.painter().rect_stroke(
            pill_rect,
            pill_r,
            Stroke::new(1.0, stroke),
            egui::epaint::StrokeKind::Inside,
        );
        if link.enabled {
            let accent_bar = Rect::from_min_max(
                Pos2::new(pill_rect.left() + 3.5 * scale, pill_rect.top() + 4.5 * scale),
                Pos2::new(pill_rect.left() + 5.8 * scale, pill_rect.bottom() - 4.5 * scale),
            );
            ui.painter()
                .rect_filled(accent_bar, 1.2 * scale, LINK_SELECTED);
        }
        let raw_source = mixer_channel_label(graph, &link.from.node_id);
        let label = tr_dynamic(language, raw_source);
        let right_reserve = if link.enabled { 8.0 } else { 28.0 } * scale;
        paint_node_line(
            ui,
            Rect::from_min_max(
                Pos2::new(
                    pill_rect.left() + if link.enabled { 10.5 } else { 8.0 } * scale,
                    pill_rect.top() + 3.5 * scale,
                ),
                Pos2::new(pill_rect.right() - right_reserve, pill_rect.bottom()),
            ),
            &label,
            FontId::proportional((10.8 * scale).clamp(8.0, 12.5)),
            text_col,
        );
        if !link.enabled {
            ui.painter().text(
                Pos2::new(pill_rect.right() - 6.0 * scale, pill_rect.center().y),
                Align2::RIGHT_CENTER,
                tr(language, "off"),
                FontId::proportional((9.2 * scale).clamp(7.5, 10.5)),
                MUTED,
            );
        }
        let channel_resp = if let Some(owner) = locked_by {
            channel_resp.on_hover_text(format!(
                "{owner} currently owns this translation session; Audio Studio cannot modify this input route"
            ))
        } else if link.enabled {
            channel_resp.on_hover_text("Active channel · Click to mute")
        } else {
            channel_resp.on_hover_text("Muted channel · Click to enable")
        };
        if channel_resp.clicked() && locked_by.is_none() {
            commands.push(CanvasCommand::SetLinkEnabled {
                link_id: link.id.clone(),
                enabled: !link.enabled,
            });
        }
    }
}

fn render_wire_preview(
    ui: &egui::Ui,
    state: &AudioStudioCanvasState,
    positions: &HashMap<GraphEndpoint, Pos2>,
) {
    let Some(pointer) = ui
        .ctx()
        .pointer_hover_pos()
        .or_else(|| ui.ctx().pointer_latest_pos())
    else {
        return;
    };
    if let Some(from) = state
        .wire_from
        .as_ref()
        .and_then(|from| positions.get(from))
    {
        graph_canvas::paint_wire(
            ui,
            graph_canvas::bezier_points(*from, pointer),
            Stroke::new(2.5, OUTPUT_PORT),
        );
    } else if let Some(to) = state
        .wire_from_input
        .as_ref()
        .and_then(|to| positions.get(to))
    {
        graph_canvas::paint_wire(
            ui,
            graph_canvas::bezier_points(pointer, *to),
            Stroke::new(2.5, OUTPUT_PORT),
        );
    } else {
        return;
    }
    ui.painter().circle_filled(pointer, 4.0, OUTPUT_PORT);
}

fn finish_wire_drag(
    graph: &AudioGraph,
    ui: &egui::Ui,
    state: &mut AudioStudioCanvasState,
    positions: &HashMap<GraphEndpoint, Pos2>,
    commands: &mut Vec<CanvasCommand>,
) {
    if !state.wire_active() || !ui.input(|input| input.pointer.any_released()) {
        return;
    }
    let pointer = ui.ctx().pointer_latest_pos();
    if let Some(from) = state.wire_from.clone() {
        let input_target = pointer.and_then(|pointer| {
            crate::ui::graph_editor::nearest_port(
                pointer,
                positions.iter().filter_map(|(endpoint, position)| {
                    (endpoint.node_id != from.node_id
                        && graph
                            .node(&endpoint.node_id)
                            .is_some_and(|node| node.kind.accepts_input(&endpoint.port_id)))
                    .then(|| (endpoint.clone(), *position))
                }),
                24.0,
            )
        });
        if let Some(commit) = state.finish_wire(input_target) {
            commands.push(CanvasCommand::CommitWire(commit));
        }
        return;
    }
    let input_node = state
        .wire_from_input
        .as_ref()
        .map(|endpoint| endpoint.node_id.clone());
    let output_target = pointer.and_then(|pointer| {
        crate::ui::graph_editor::nearest_port(
            pointer,
            positions.iter().filter_map(|(endpoint, position)| {
                (input_node.as_ref() != Some(&endpoint.node_id)
                    && graph
                        .node(&endpoint.node_id)
                        .is_some_and(|node| node.kind.provides_output(&endpoint.port_id)))
                .then(|| (endpoint.clone(), *position))
            }),
            24.0,
        )
    });
    if let Some(from) = output_target
        && let Some(commit) = state.finish_reverse_wire(from)
    {
        commands.push(CanvasCommand::CommitWire(commit));
    } else {
        state.cancel_wire();
    }
}

pub(crate) fn render(
    snapshot: &AudioStudioUiSnapshot,
    ui: &mut egui::Ui,
    language: crate::i18n::UiLanguage,
) -> Vec<AudioStudioUiAction> {
    ui.scope(|ui| {
        graph_style::apply(ui);
        render_scoped(snapshot, ui, language)
    })
    .inner
}

fn render_scoped(
    snapshot: &AudioStudioUiSnapshot,
    ui: &mut egui::Ui,
    language: crate::i18n::UiLanguage,
) -> Vec<AudioStudioUiAction> {
    let id = state_id(ui);
    let mut state = ui.ctx().data_mut(|data| {
        data.get_temp::<AudioStudioCanvasState>(id)
            .unwrap_or_default()
    });
    let mut actions = Vec::new();

    if state
        .editor
        .reset_for_graph(snapshot.selected_graph.id.0.clone())
    {
        state.history.clear();
    }

    render_header(snapshot, ui, &mut state, &mut actions, language);
    ui.add_space(8.0);

    let mut commands = Vec::new();
    if state.show_graph {
        render_graph_canvas(
            snapshot,
            ui,
            &mut state,
            &mut commands,
            &mut actions,
            language,
        );
    } else {
        let before_actions = actions.len();
        render_quick_controls(snapshot, ui, &mut actions, language);
        if actions.len() != before_actions {
            state.history.push(snapshot.selected_graph.clone());
        }
    }
    for command in commands {
        if matches!(
            command,
            CanvasCommand::MoveNode { .. }
                | CanvasCommand::UpdateNode(_)
                | CanvasCommand::CommitWire(_)
                | CanvasCommand::DeleteLink(_)
                | CanvasCommand::RemoveNode(_)
                | CanvasCommand::SetNodeDevice { .. }
                | CanvasCommand::SetSystemAudioCapture { .. }
                | CanvasCommand::SetLinkEnabled { .. }
                | CanvasCommand::SetNodeVoiceMeeterBus { .. }
                | CanvasCommand::SetNodeGain { .. }
                | CanvasCommand::SetNoiseGateThreshold { .. }
        ) {
            state.history.push(snapshot.selected_graph.clone());
        }
        let action = match command {
            CanvasCommand::UpdateNode(node) => AudioStudioUiAction::UpdateNode(node),
            CanvasCommand::DiscoverApplications => AudioStudioUiAction::DiscoverApplications,
            CanvasCommand::ReplaceGraph(graph) => AudioStudioUiAction::ReplaceSelectedGraph(graph),
            CanvasCommand::MoveNode { node_id, position } => {
                AudioStudioUiAction::MoveNode { node_id, position }
            }
            CanvasCommand::CommitWire(commit) => match (commit.replaced, commit.to) {
                (Some(link_id), Some(to)) => AudioStudioUiAction::Rewire {
                    link_id,
                    from: commit.from,
                    to,
                },
                (Some(link_id), None) => AudioStudioUiAction::DeleteLink(link_id),
                (None, Some(to)) => AudioStudioUiAction::Connect {
                    from: commit.from,
                    to,
                },
                (None, None) => continue,
            },
            CanvasCommand::DeleteLink(link_id) => AudioStudioUiAction::DeleteLink(link_id),
            CanvasCommand::RemoveNode(node_id) => AudioStudioUiAction::RemoveNode(node_id),
            CanvasCommand::SetNodeDevice { node_id, device_id } => {
                AudioStudioUiAction::SetNodeDevice { node_id, device_id }
            }
            CanvasCommand::SetSystemAudioCapture { node_id, capture } => {
                AudioStudioUiAction::SetSystemAudioCapture { node_id, capture }
            }
            CanvasCommand::SetLinkEnabled { link_id, enabled } => {
                AudioStudioUiAction::SetLinkEnabled { link_id, enabled }
            }
            CanvasCommand::SetNodeVoiceMeeterBus { node_id, bus } => {
                AudioStudioUiAction::SetNodeVoiceMeeterBus { node_id, bus }
            }
            CanvasCommand::SetNodeGain { node_id, gain_db } => {
                AudioStudioUiAction::SetNodeGain { node_id, gain_db }
            }
            CanvasCommand::SetNoiseGateThreshold {
                node_id,
                threshold_db,
            } => AudioStudioUiAction::SetNoiseGateThreshold {
                node_id,
                threshold_db,
            },
            CanvasCommand::ChooseMedia(node_id) => AudioStudioUiAction::ChooseMedia(node_id),
            CanvasCommand::EnqueueTts { node_id, text } => {
                AudioStudioUiAction::EnqueueTts { node_id, text }
            }
        };
        actions.push(action);
    }
    ui.ctx().data_mut(|data| data.insert_temp(id, state));
    actions
}

fn downstream_processor_nodes<'a>(
    graph: &'a AudioGraph,
    source_id: &NodeId,
) -> (Option<&'a AudioNode>, Option<&'a AudioNode>) {
    let mut gate = None;
    let mut gain = None;
    let mut frontier = vec![source_id.clone()];
    let mut visited = HashSet::new();
    while let Some(current) = frontier.pop() {
        if !visited.insert(current.clone()) {
            continue;
        }
        for link in graph.links.iter().filter(|l| l.from.node_id == current) {
            let Some(target) = graph.node(&link.to.node_id) else {
                continue;
            };
            match &target.kind {
                AudioNodeKind::Processing {
                    processor: AudioProcessor::NoiseGate { .. },
                } => {
                    if gate.is_none() {
                        gate = Some(target);
                    }
                    frontier.push(target.id.clone());
                }
                AudioNodeKind::Processing {
                    processor: AudioProcessor::Gain { .. },
                } => {
                    if gain.is_none() {
                        gain = Some(target);
                    }
                    frontier.push(target.id.clone());
                }
                _ => {}
            }
        }
    }
    (gate, gain)
}

fn upstream_gain_node<'a>(graph: &'a AudioGraph, sink_id: &NodeId) -> Option<&'a AudioNode> {
    graph
        .links
        .iter()
        .filter(|l| l.to.node_id == *sink_id)
        .find_map(|l| graph.node(&l.from.node_id))
        .filter(|node| is_gain_node(node))
}

fn render_quick_controls(
    snapshot: &AudioStudioUiSnapshot,
    ui: &mut egui::Ui,
    actions: &mut Vec<AudioStudioUiAction>,
    language: crate::i18n::UiLanguage,
) {
    let graph = &snapshot.selected_graph;
    let live = matches!(snapshot.lifecycle, AudioStudioLifecycle::Active { .. })
        || snapshot.host_audio.translation_workflow_running;
    egui::ScrollArea::vertical()
        .id_salt("audio_studio_quick_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let max_w = ui.available_width().min(760.0);
            ui.set_max_width(max_w);

            let input_nodes: Vec<_> = graph
                .nodes
                .iter()
                .filter(|node| {
                    matches!(
                        node.kind,
                        AudioNodeKind::Microphone { .. } | AudioNodeKind::SystemAudio { .. }
                    )
                })
                .collect();
            if !input_nodes.is_empty() {
                ui.label(
                    RichText::new(tr(language, "Inputs"))
                        .size(13.0)
                        .color(MUTED)
                        .strong(),
                );
                ui.add_space(6.0);
                for (idx, node) in input_nodes.into_iter().enumerate() {
                    if idx > 0 {
                        ui.add_space(10.0);
                    }
                    let locked = snapshot.host_audio.translation_workflow_locked_by.is_some()
                        && graph.reaches_asr_sink(&node.id);
                    ui.push_id(("quick_input", &node.id.0), |ui| {
                        components::card(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                let mut enabled = !node.bypassed;
                                if ui
                                    .add_enabled_ui(!locked, |ui| {
                                        components::pill_toggle(ui, &mut enabled)
                                    })
                                    .inner
                                    .changed()
                                {
                                    let mut next = node.clone();
                                    next.bypassed = !enabled;
                                    actions.push(AudioStudioUiAction::UpdateNode(next));
                                }
                                ui.strong(tr_dynamic(language, &node.label));
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let (meter_id, raw_level) = match &node.kind {
                                            AudioNodeKind::Microphone { .. } => {
                                                ("quick_mic", snapshot.signal_levels.microphone)
                                            }
                                            _ => (
                                                "quick_sys",
                                                snapshot.signal_levels.system_audio,
                                            ),
                                        };
                                        components::segmented_audio_meter(
                                            ui,
                                            meter_id,
                                            raw_level,
                                            raw_level > 0.02,
                                            live && !node.bypassed,
                                        );
                                    },
                                );
                            });
                            ui.add_space(8.0);
                            ui.add_enabled_ui(!locked && !node.bypassed, |ui| {
                                match &node.kind {
                                    AudioNodeKind::Microphone { .. } => {
                                        let role = AudioDeviceRole::MicrophoneCapture;
                                        components::combobox_ui_with_width(
                                            ui,
                                            "mic_device",
                                            device_selection_text(
                                                &node.kind,
                                                &snapshot.host_audio,
                                                language,
                                            ),
                                            Some(ui.available_width().min(420.0)),
                                            |ui| {
                                                if components::selectable_label(
                                                    ui,
                                                    node.kind.selected_device().is_none(),
                                                    tr(language, "System default"),
                                                )
                                                .clicked()
                                                {
                                                    actions.push(
                                                        AudioStudioUiAction::SetNodeDevice {
                                                            node_id: node.id.clone(),
                                                            device_id: None,
                                                        },
                                                    );
                                                }
                                                for device in snapshot
                                                    .host_audio
                                                    .devices
                                                    .iter()
                                                    .filter(|d| {
                                                        d.role == role && !d.id.0.is_empty()
                                                    })
                                                {
                                                    if components::selectable_label(
                                                        ui,
                                                        node.kind.selected_device()
                                                            == Some(&device.id),
                                                        &device.name,
                                                    )
                                                    .clicked()
                                                    {
                                                        actions.push(
                                                            AudioStudioUiAction::SetNodeDevice {
                                                                node_id: node.id.clone(),
                                                                device_id: Some(device.id.clone()),
                                                            },
                                                        );
                                                    }
                                                }
                                            },
                                        );
                                    }
                                    AudioNodeKind::SystemAudio { capture } => {
                                        let endpoint_mode =
                                            matches!(capture, SystemAudioCapture::Endpoint { .. });
                                        ui.horizontal_wrapped(|ui| {
                                            components::combobox_ui_with_width(
                                                ui,
                                                "sys_mode",
                                                tr(
                                                    language,
                                                    if endpoint_mode {
                                                        "Entire output device"
                                                    } else {
                                                        "One application"
                                                    },
                                                ),
                                                Some(180.0),
                                                |ui| {
                                                    if components::selectable_label(
                                                        ui,
                                                        endpoint_mode,
                                                        tr(language, "Entire output device"),
                                                    )
                                                    .clicked()
                                                        && !endpoint_mode
                                                    {
                                                        actions.push(
                                                            AudioStudioUiAction::SetSystemAudioCapture {
                                                                node_id: node.id.clone(),
                                                                capture: SystemAudioCapture::Endpoint {
                                                                    device_id: None,
                                                                    capture_policy: SystemCapturePolicy::SuppressDuringOwnTts,
                                                                },
                                                            },
                                                        );
                                                    }
                                                    if components::selectable_label(
                                                        ui,
                                                        !endpoint_mode,
                                                        tr(language, "One application"),
                                                    )
                                                    .clicked()
                                                        && endpoint_mode
                                                    {
                                                        actions.push(
                                                            AudioStudioUiAction::SetSystemAudioCapture {
                                                                node_id: node.id.clone(),
                                                                capture: SystemAudioCapture::Application {
                                                                    application: None,
                                                                    resolved_process_id: None,
                                                                },
                                                            },
                                                        );
                                                    }
                                                },
                                            );
                                            match capture {
                                                SystemAudioCapture::Endpoint {
                                                    device_id,
                                                    capture_policy,
                                                } => {
                                                    let selected_name = device_id
                                                        .as_ref()
                                                        .and_then(|id| {
                                                            snapshot.host_audio.devices.iter().find(
                                                                |d| {
                                                                    d.role
                                                                        == AudioDeviceRole::SystemAudioCapture
                                                                        && &d.id == id
                                                                },
                                                            )
                                                        })
                                                        .map(|d| d.name.as_str())
                                                        .unwrap_or_else(|| {
                                                            tr(language, "System default")
                                                        });
                                                    components::combobox_ui_with_width(
                                                        ui,
                                                        "sys_endpoint",
                                                        selected_name,
                                                        Some(ui.available_width().min(300.0)),
                                                        |ui| {
                                                            if components::selectable_label(
                                                                ui,
                                                                device_id.is_none(),
                                                                tr(language, "System default"),
                                                            )
                                                            .clicked()
                                                            {
                                                                actions.push(
                                                                    AudioStudioUiAction::SetSystemAudioCapture {
                                                                        node_id: node.id.clone(),
                                                                        capture: SystemAudioCapture::Endpoint {
                                                                            device_id: None,
                                                                            capture_policy: *capture_policy,
                                                                        },
                                                                    },
                                                                );
                                                            }
                                                            for device in snapshot
                                                                .host_audio
                                                                .devices
                                                                .iter()
                                                                .filter(|d| {
                                                                    d.role
                                                                        == AudioDeviceRole::SystemAudioCapture
                                                                        && !d.id.0.is_empty()
                                                                })
                                                            {
                                                                if components::selectable_label(
                                                                    ui,
                                                                    device_id.as_ref()
                                                                        == Some(&device.id),
                                                                    &device.name,
                                                                )
                                                                .clicked()
                                                                {
                                                                    actions.push(
                                                                        AudioStudioUiAction::SetSystemAudioCapture {
                                                                            node_id: node.id.clone(),
                                                                            capture: SystemAudioCapture::Endpoint {
                                                                                device_id: Some(device.id.clone()),
                                                                                capture_policy: *capture_policy,
                                                                            },
                                                                        },
                                                                    );
                                                                }
                                                            }
                                                        },
                                                    );
                                                }
                                                SystemAudioCapture::Application {
                                                    application,
                                                    ..
                                                } => {
                                                    let selected_app = application
                                                        .as_ref()
                                                        .map(|app| {
                                                            application_display_name(
                                                                app,
                                                                &snapshot.host_audio,
                                                            )
                                                        })
                                                        .unwrap_or_else(|| {
                                                            tr(language, "Select an application…")
                                                        });
                                                    let combo = components::combobox_ui_with_width(
                                                        ui,
                                                        "sys_app",
                                                        selected_app,
                                                        Some(ui.available_width().min(300.0)),
                                                        |ui| {
                                                            for candidate in
                                                                &snapshot.host_audio.applications
                                                            {
                                                                let selected = application
                                                                    .as_ref()
                                                                    .is_some_and(|a| {
                                                                        a.id == candidate.id
                                                                    });
                                                                if components::selectable_label(
                                                                    ui,
                                                                    selected,
                                                                    &candidate.display_name,
                                                                )
                                                                .clicked()
                                                                {
                                                                    actions.push(
                                                                        AudioStudioUiAction::SetSystemAudioCapture {
                                                                            node_id: node.id.clone(),
                                                                            capture: SystemAudioCapture::Application {
                                                                                application: Some(ApplicationSelection {
                                                                                    id: candidate.id.clone(),
                                                                                    display_name: candidate.display_name.clone(),
                                                                                }),
                                                                                resolved_process_id: None,
                                                                            },
                                                                        },
                                                                    );
                                                                }
                                                            }
                                                        },
                                                    );
                                                    if combo.response.clicked() {
                                                        actions.push(
                                                            AudioStudioUiAction::DiscoverApplications,
                                                        );
                                                    }
                                                }
                                            }
                                        });
                                    }
                                    _ => {}
                                }
                                let (gate_node, gain_node) =
                                    downstream_processor_nodes(graph, &node.id);
                                if let Some(gain) = gain_node {
                                    ui.add_space(6.0);
                                    let mut db = gain_node_value(gain);
                                    ui.horizontal(|ui| {
                                        ui.weak(tr(language, "Gain"));
                                        if ui
                                            .add(
                                                egui::Slider::new(&mut db, -24.0..=14.0)
                                                    .suffix(" dB")
                                                    .fixed_decimals(1),
                                            )
                                            .changed()
                                        {
                                            actions.push(AudioStudioUiAction::SetNodeGain {
                                                node_id: gain.id.clone(),
                                                gain_db: db,
                                            });
                                        }
                                        if db.abs() > 0.05
                                            && ui.small_button("0 dB").clicked()
                                        {
                                            actions.push(AudioStudioUiAction::SetNodeGain {
                                                node_id: gain.id.clone(),
                                                gain_db: 0.0,
                                            });
                                        }
                                    });
                                }
                                if let Some(gate) = gate_node
                                    && let AudioNodeKind::Processing {
                                        processor: AudioProcessor::NoiseGate { threshold_db },
                                    } = gate.kind
                                {
                                    ui.add_space(4.0);
                                    let mut thresh = threshold_db;
                                    ui.horizontal(|ui| {
                                        ui.weak(tr(language, "Volume threshold"));
                                        if ui
                                            .add(
                                                egui::Slider::new(&mut thresh, -80.0..=0.0)
                                                    .suffix(" dB")
                                                    .fixed_decimals(0),
                                            )
                                            .changed()
                                        {
                                            actions.push(
                                                AudioStudioUiAction::SetNoiseGateThreshold {
                                                    node_id: gate.id.clone(),
                                                    threshold_db: thresh,
                                                },
                                            );
                                        }
                                    });
                                }
                            });
                        });
                    });
                }
                ui.add_space(16.0);
            }

            let output_nodes: Vec<_> = graph
                .nodes
                .iter()
                .filter(|node| {
                    matches!(
                        node.kind,
                        AudioNodeKind::MonitorOutput { .. }
                            | AudioNodeKind::GameMicrophoneOutput { .. }
                    )
                })
                .collect();
            if !output_nodes.is_empty() {
                ui.label(
                    RichText::new(tr(language, "Outputs"))
                        .size(13.0)
                        .color(MUTED)
                        .strong(),
                );
                ui.add_space(6.0);
                for (idx, node) in output_nodes.into_iter().enumerate() {
                    if idx > 0 {
                        ui.add_space(10.0);
                    }
                    let Some(role) = device_role(&node.kind) else {
                        continue;
                    };
                    ui.push_id(("quick_output", &node.id.0), |ui| {
                        components::card(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                let mut enabled = !node.bypassed;
                                if components::pill_toggle(ui, &mut enabled).changed() {
                                    let mut next = node.clone();
                                    next.bypassed = !enabled;
                                    actions.push(AudioStudioUiAction::UpdateNode(next));
                                }
                                ui.strong(tr_dynamic(language, &node.label));
                            });
                            ui.add_space(8.0);
                            ui.add_enabled_ui(!node.bypassed, |ui| {
                                components::combobox_ui_with_width(
                                    ui,
                                    "out_device",
                                    device_selection_text(
                                        &node.kind,
                                        &snapshot.host_audio,
                                        language,
                                    ),
                                    Some(ui.available_width().min(420.0)),
                                    |ui| {
                                        let auto_label = if role
                                            == AudioDeviceRole::GameMicrophoneSink
                                        {
                                            tr(language, "Automatic")
                                        } else {
                                            tr(language, "System default")
                                        };
                                        if components::selectable_label(
                                            ui,
                                            node.kind.selected_device().is_none(),
                                            auto_label,
                                        )
                                        .clicked()
                                        {
                                            actions.push(AudioStudioUiAction::SetNodeDevice {
                                                node_id: node.id.clone(),
                                                device_id: None,
                                            });
                                        }
                                        for device in snapshot
                                            .host_audio
                                            .devices
                                            .iter()
                                            .filter(|d| d.role == role && !d.id.0.is_empty())
                                        {
                                            if components::selectable_label(
                                                ui,
                                                node.kind.selected_device() == Some(&device.id),
                                                &device.name,
                                            )
                                            .clicked()
                                            {
                                                actions.push(AudioStudioUiAction::SetNodeDevice {
                                                    node_id: node.id.clone(),
                                                    device_id: Some(device.id.clone()),
                                                });
                                                if role == AudioDeviceRole::GameMicrophoneSink
                                                    && device.voicemeeter_strip_index.is_none()
                                                {
                                                    actions.push(
                                                        AudioStudioUiAction::SetNodeVoiceMeeterBus {
                                                            node_id: node.id.clone(),
                                                            bus: None,
                                                        },
                                                    );
                                                }
                                            }
                                        }
                                    },
                                );
                                if let Some(gain) = upstream_gain_node(graph, &node.id) {
                                    ui.add_space(6.0);
                                    let mut db = gain_node_value(gain);
                                    ui.horizontal(|ui| {
                                        ui.weak(tr(language, "Gain"));
                                        if ui
                                            .add(
                                                egui::Slider::new(&mut db, -24.0..=14.0)
                                                    .suffix(" dB")
                                                    .fixed_decimals(1),
                                            )
                                            .changed()
                                        {
                                            actions.push(AudioStudioUiAction::SetNodeGain {
                                                node_id: gain.id.clone(),
                                                gain_db: db,
                                            });
                                        }
                                    });
                                }
                                if let AudioNodeKind::GameMicrophoneOutput { follow_tts, .. } =
                                    node.kind
                                {
                                    ui.add_space(6.0);
                                    let mut mode = follow_tts;
                                    if components::toggle_with_label(
                                        ui,
                                        &mut mode,
                                        tr(language, "Follow TTS switch"),
                                    )
                                    .changed()
                                    {
                                        let mut next = node.clone();
                                        if let AudioNodeKind::GameMicrophoneOutput {
                                            follow_tts,
                                            ..
                                        } = &mut next.kind
                                        {
                                            *follow_tts = mode;
                                        }
                                        actions.push(AudioStudioUiAction::UpdateNode(next));
                                    }
                                    if let Some(target) =
                                        voicemeeter_target(node, &snapshot.host_audio)
                                    {
                                        let bus = selected_voicemeeter_bus(node);
                                        ui.add_space(4.0);
                                        ui.horizontal_wrapped(|ui| {
                                            components::combobox_ui_with_width(
                                                ui,
                                                "bus",
                                                bus.label(),
                                                Some(100.0),
                                                |ui| {
                                                    for candidate in
                                                        target.snapshot.edition.supported_buses()
                                                    {
                                                        if components::selectable_label(
                                                            ui,
                                                            bus == *candidate,
                                                            candidate.label(),
                                                        )
                                                        .clicked()
                                                        {
                                                            actions.push(
                                                                AudioStudioUiAction::SetNodeVoiceMeeterBus {
                                                                    node_id: node.id.clone(),
                                                                    bus: Some(*candidate),
                                                                },
                                                            );
                                                        }
                                                    }
                                                },
                                            );
                                            let target_mic = paired_recording_device(bus);
                                            ui.weak(format!(
                                                "{}:",
                                                tr(language, "Select this microphone in VRChat")
                                            ));
                                            ui.strong(target_mic);
                                            if components::copy_button(ui, tr(language, "Copy"))
                                                .clicked()
                                            {
                                                ui.ctx().copy_text(target_mic.to_owned());
                                            }
                                        });
                                    } else {
                                        let hint = "In the target app, select the recording end of the chosen virtual cable.";
                                        #[cfg(target_os = "linux")]
                                        let hint = if node
                                            .kind
                                            .selected_device()
                                            .map(|id| &id.0)
                                            .or_else(|| {
                                                snapshot
                                                    .host_audio
                                                    .automatic_device(
                                                        AudioDeviceRole::GameMicrophoneSink,
                                                    )
                                                    .map(|device| &device.id.0)
                                            })
                                            .is_some_and(|id| {
                                                id == crate::audio_linux::VIRTUAL_SINK_NAME
                                            }) {
                                            "In the target app, select XRTranslate Microphone."
                                        } else {
                                            hint
                                        };
                                        ui.weak(tr(language, hint));
                                    }
                                }
                            });
                        });
                    });
                }
            }
            ui.add_space(12.0);
            if !snapshot.host_audio.devices.iter().any(|device| {
                device.role == AudioDeviceRole::GameMicrophoneSink && !device.id.0.is_empty()
            }) {
                #[cfg(windows)]
                ui.hyperlink_to(
                    tr(language, "Get a virtual audio cable"),
                    "https://vb-audio.com/Cable/",
                );
                #[cfg(target_os = "linux")]
                ui.hyperlink_to(
                    tr(language, "Virtual microphone unavailable · Troubleshoot"),
                    "https://github.com/NowLoadY/XRTranslate/blob/main/docs/linux-build.md#virtual-microphone-output",
                );
            }
        });
}

fn render_header(
    snapshot: &AudioStudioUiSnapshot,
    ui: &mut egui::Ui,
    state: &mut AudioStudioCanvasState,
    actions: &mut Vec<AudioStudioUiAction>,
    language: crate::i18n::UiLanguage,
) {
    let is_default = snapshot.selected_graph.id.0 == crate::audio_studio::DEFAULT_AUDIO_GRAPH_ID;
    let unlocked = snapshot.host_audio.translation_workflow_locked_by.is_none();
    let rename_id = ui.make_persistent_id("audio_graph_name");
    let mut focus_name = false;
    let compact = ui.available_width() < 500.0;

    let render_graph_selector = |ui: &mut egui::Ui,
                                 state: &mut AudioStudioCanvasState,
                                 actions: &mut Vec<AudioStudioUiAction>,
                                 focus_name: &mut bool| {
        let name = if is_default {
            tr(language, "Default")
        } else {
            &snapshot.selected_graph.name
        };
        crate::ui::components::combobox_ui_with_width(
            ui,
            "audio_graph",
            name,
            Some(if compact { 130.0 } else { 190.0 }),
            |ui| {
                for default_group in [true, false] {
                    for (id, name) in &snapshot.graphs {
                        if (id.0 == crate::audio_studio::DEFAULT_AUDIO_GRAPH_ID) != default_group {
                            continue;
                        }
                        let label = if default_group {
                            tr(language, "Default")
                        } else {
                            name
                        };
                        if components::selectable_label(
                            ui,
                            *id == snapshot.selected_graph.id,
                            label,
                        )
                        .clicked()
                        {
                            if *id != snapshot.selected_graph.id {
                                actions.push(AudioStudioUiAction::SelectGraph(id.clone()));
                            }
                            state.rename_graph = None;
                            state.pending_graph_delete = false;
                            state.pending_safe_reset = false;
                            ui.close();
                        }
                    }
                    if default_group && snapshot.graphs.len() > 1 {
                        ui.separator();
                    }
                }
            },
        );
        ui.menu_button("⋯", |ui| {
            if components::button(ui, tr(language, "New graph")).clicked() {
                actions.push(AudioStudioUiAction::NewGraph);
                state.show_graph = true;
                state.rename_graph = Some(String::new());
                state.pending_graph_delete = false;
                state.pending_safe_reset = false;
                *focus_name = true;
                ui.close();
            }
            if components::button(ui, tr(language, "Duplicate graph")).clicked() {
                actions.push(AudioStudioUiAction::DuplicateGraph);
                state.rename_graph = None;
                state.pending_graph_delete = false;
                state.pending_safe_reset = false;
                ui.close();
            }
            if ui
                .add_enabled(!is_default, egui::Button::new(tr(language, "Rename")))
                .clicked()
            {
                state.rename_graph = Some(snapshot.selected_graph.name.clone());
                state.pending_graph_delete = false;
                state.pending_safe_reset = false;
                *focus_name = true;
                ui.close();
            }
            if ui
                .add_enabled(!is_default, egui::Button::new(tr(language, "Delete graph")))
                .clicked()
            {
                state.pending_graph_delete = true;
                state.pending_safe_reset = false;
                state.rename_graph = None;
                ui.close();
            }
            ui.separator();
            if components::button(ui, tr(language, "Reset graph")).clicked() {
                state.pending_safe_reset = true;
                state.pending_graph_delete = false;
                state.rename_graph = None;
                ui.close();
            }
        });
    };

    if compact {
        ui.horizontal(|ui| {
            ui.heading(tr(language, "Audio Studio"));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_enabled_ui(unlocked, |ui| {
                    render_graph_selector(ui, state, actions, &mut focus_name);
                })
                .response
                .on_disabled_hover_text(tr(language, "Stop translation to switch graphs"));
            });
        });
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            route_lifecycle_chip(ui, &snapshot.lifecycle, language);
        });
    } else {
        ui.horizontal_wrapped(|ui| {
            ui.heading(tr(language, "Audio Studio"));
            ui.add_enabled_ui(unlocked, |ui| {
                render_graph_selector(ui, state, actions, &mut focus_name);
            })
            .response
            .on_disabled_hover_text(tr(language, "Stop translation to switch graphs"));
            route_lifecycle_chip(ui, &snapshot.lifecycle, language);
        });
    }
    if let Some(mut name) = state.rename_graph.clone() {
        ui.horizontal(|ui| {
            let edit = ui.add(
                egui::TextEdit::singleline(&mut name)
                    .id(rename_id)
                    .hint_text(tr(language, "Graph name"))
                    .desired_width(220.0),
            );
            if focus_name {
                edit.request_focus();
            }
            let apply = ui
                .add_enabled(
                    !name.trim().is_empty(),
                    egui::Button::new(tr(language, "Rename")),
                )
                .clicked()
                || (edit.lost_focus()
                    && ui.input(|input| input.key_pressed(egui::Key::Enter))
                    && !name.trim().is_empty());
            if apply {
                actions.push(AudioStudioUiAction::RenameGraph(name.clone()));
                state.rename_graph = None;
            } else if components::button(ui, tr(language, "Cancel")).clicked() {
                state.rename_graph = None;
            } else {
                state.rename_graph = Some(name);
            }
        });
    }
    if snapshot.dirty
        && !ui.ctx().text_edit_focused()
        && ui.input_mut(|input| input.consume_key(egui::Modifiers::COMMAND, egui::Key::S))
    {
        actions.push(AudioStudioUiAction::Save);
    }
    ui.horizontal_wrapped(|ui| {
        egui::Frame::new()
            .fill(crate::ui::theme::history_viewport())
            .stroke(egui::Stroke::new(
                1.0,
                crate::ui::theme::border().gamma_multiply(0.45),
            ))
            .corner_radius(egui::CornerRadius::same(10))
            .inner_margin(egui::Margin::same(2))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    components::selectable_value(
                        ui,
                        &mut state.show_graph,
                        true,
                        tr(language, "Node graph"),
                    );
                    components::selectable_value(
                        ui,
                        &mut state.show_graph,
                        false,
                        tr(language, "Quick controls"),
                    );
                });
            });
        ui.separator();
        if state.show_graph {
            ui.menu_button(tr(language, "+ Node"), |ui| {
                render_add_node_menu(snapshot, state, ui, actions)
            });
            if graph_style::toolbar_button(ui, tr(language, "Auto layout"), true).clicked() {
                let arranged = auto_layout_graph(&snapshot.selected_graph, &snapshot.host_audio);
                if arranged != snapshot.selected_graph {
                    state.history.push(snapshot.selected_graph.clone());
                    actions.push(AudioStudioUiAction::ReplaceSelectedGraph(arranged));
                    state.canvas.fit_pending = true;
                }
            }
            if graph_style::toolbar_button(ui, tr(language, "Fit graph"), true).clicked() {
                state.canvas.fit_pending = true;
            }
            for (label, delta, hint) in [("−", -120.0, "Zoom out"), ("+", 120.0, "Zoom in")] {
                if graph_style::toolbar_button(ui, label, true)
                    .on_hover_text(tr(language, hint))
                    .clicked()
                {
                    state.canvas.zoom_from_center(delta);
                }
            }
        }
        if graph_style::toolbar_button(ui, tr(language, "Undo"), state.history.can_undo())
            .clicked()
            && let Some(previous) = state.history.undo(snapshot.selected_graph.clone())
        {
            actions.push(AudioStudioUiAction::ReplaceSelectedGraph(previous));
        }
        if graph_style::toolbar_button(ui, tr(language, "Redo"), state.history.can_redo())
            .clicked()
            && let Some(next) = state.history.redo(snapshot.selected_graph.clone())
        {
            actions.push(AudioStudioUiAction::ReplaceSelectedGraph(next));
        }
        if state.show_graph
            && (!state.selected_nodes.is_empty() || !state.selected_links.is_empty())
            && graph_style::toolbar_button(ui, tr(language, "Delete selection"), true).clicked()
        {
            state.history.push(snapshot.selected_graph.clone());
            let (nodes, links) = state.take_selection();
            actions.extend(nodes.into_iter().map(AudioStudioUiAction::RemoveNode));
            actions.extend(links.into_iter().map(AudioStudioUiAction::DeleteLink));
        }
        let issue_count = snapshot.validation.issues.len()
            + snapshot.risk_report.blocking_count()
            + snapshot.risk_report.warning_count();
        let has_error = snapshot.last_error.is_some()
            || matches!(snapshot.lifecycle, AudioStudioLifecycle::Error { .. });
        let label = if issue_count > 0 {
            format!("⚠ {issue_count}")
        } else if has_error {
            tr(language, "Audio error").into()
        } else {
            tr(language, "Status").into()
        };
        ui.menu_button(
            RichText::new(label).color(if has_error {
                ERROR
            } else if issue_count > 0 {
                WARNING
            } else {
                MUTED
            }),
            |ui| {
                ui.set_width(440.0);
                egui::ScrollArea::vertical()
                    .max_height(420.0)
                    .show(ui, |ui| render_status(snapshot, ui, language));
            },
        );
    });
    if state.pending_safe_reset || state.pending_graph_delete {
        let deleting = state.pending_graph_delete;
        let graph_name = if is_default {
            tr(language, "Default").to_owned()
        } else {
            snapshot.selected_graph.name.clone()
        };
        if let Some(confirmed) = crate::ui::modal::confirm(
            ui.ctx(),
            ui.make_persistent_id("audio_studio_confirm"),
            language,
            tr(
                language,
                if deleting {
                    "Delete this graph?"
                } else {
                    "Restore the default layout?"
                },
            ),
            &graph_name,
            tr(language, if deleting { "Delete" } else { "Reset graph" }),
            unlocked,
        ) {
            if confirmed {
                actions.push(if deleting {
                    AudioStudioUiAction::DeleteGraph
                } else {
                    AudioStudioUiAction::ResetToDefault
                });
                state.history.clear();
                state.clear_selection();
                state.canvas.fit_pending = true;
                state.rename_graph = None;
            }
            state.pending_safe_reset = false;
            state.pending_graph_delete = false;
        }
    }
}

fn asr_path_node_ids(graph: &AudioGraph) -> Option<HashSet<NodeId>> {
    let sinks = graph
        .nodes
        .iter()
        .filter(|node| !node.bypassed && matches!(node.kind, AudioNodeKind::AsrTap))
        .map(|node| node.id.clone())
        .collect::<Vec<_>>();
    let [sink] = sinks.as_slice() else {
        return None;
    };
    let mut path = HashSet::new();
    let mut pending = vec![sink.clone()];
    while let Some(node_id) = pending.pop() {
        if !path.insert(node_id.clone()) {
            continue;
        }
        pending.extend(
            graph
                .links
                .iter()
                .filter(|link| link.to.node_id == node_id)
                .filter_map(|link| {
                    graph
                        .node(&link.from.node_id)
                        .filter(|node| !node.bypassed)
                        .map(|_| link.from.node_id.clone())
                }),
        );
    }
    Some(path)
}

fn asr_path_is_ready(snapshot: &AudioStudioUiSnapshot) -> bool {
    let Some(path) = asr_path_node_ids(&snapshot.resolved_graph) else {
        return false;
    };
    !snapshot.validation.issues.iter().any(|issue| {
        if let Some(node_id) = &issue.node_id {
            return path.contains(node_id);
        }
        if let Some(link_id) = &issue.link_id {
            return snapshot.resolved_graph.links.iter().any(|link| {
                &link.id == link_id
                    && (path.contains(&link.from.node_id) || path.contains(&link.to.node_id))
            });
        }
        true
    })
}

fn render_status(
    snapshot: &AudioStudioUiSnapshot,
    ui: &mut egui::Ui,
    language: crate::i18n::UiLanguage,
) {
    ui.horizontal_wrapped(|ui| {
        workflow_status_chip(ui, snapshot.host_audio.translation_workflow_running);
        if snapshot.host_audio.discovery_complete {
            ui.label(
                RichText::new(format!(
                    "{} devices · {} apps",
                    snapshot.host_audio.devices.len(),
                    snapshot.host_audio.applications.len()
                ))
                .small()
                .color(MUTED),
            );
        } else {
            ui.spinner();
            ui.label("Discovering audio devices…");
        }
    });
    if let Some(input_mode) = current_asr_input_mode(&snapshot.resolved_graph) {
        status_text(
            ui,
            &format!("Recognition · {}", input_mode.label()),
            if asr_path_is_ready(snapshot) {
                SUCCESS
            } else {
                WARNING
            },
        );
    }
    render_game_microphone_status(snapshot, ui);
    if let Some(voicemeeter) = snapshot.host_audio.voicemeeter.as_ref() {
        render_voicemeeter_status(snapshot, voicemeeter, ui);
        render_voicemeeter_advanced(voicemeeter, ui);
    }
    if let Some(error) = snapshot
        .last_error
        .as_deref()
        .or_else(|| match &snapshot.lifecycle {
            AudioStudioLifecycle::Error { message, .. } => Some(message.as_str()),
            _ => None,
        })
    {
        ui.separator();
        crate::ui::components::error_notice(ui, language, error);
    }
    if !snapshot.validation.issues.is_empty() {
        ui.separator();
        for issue in &snapshot.validation.issues {
            let target = issue
                .node_id
                .as_ref()
                .and_then(|id| snapshot.selected_graph.node(id))
                .map(|node| node.label.as_str());
            if let Some(target) = target {
                ui.label(RichText::new(target).strong().color(INK));
            }
            ui.label(RichText::new(&issue.message).color(ERROR));
        }
    }
    for risk in &snapshot.risk_report.risks {
        ui.separator();
        let color = match risk.severity {
            RouteRiskSeverity::Blocking => ERROR,
            RouteRiskSeverity::Warning => WARNING,
            RouteRiskSeverity::Info => MUTED,
        };
        egui::CollapsingHeader::new(RichText::new(&risk.summary).color(color))
            .id_salt((&risk.summary, &risk.node_ids))
            .show(ui, |ui| {
                ui.label(&risk.detail);
                ui.label(RichText::new(&risk.remediation).color(MUTED));
            });
    }
    if snapshot.validation.is_valid() && snapshot.risk_report.risks.is_empty() {
        ui.label(RichText::new("Audio system ready").color(SUCCESS));
    }
}

fn render_add_node_menu(
    snapshot: &AudioStudioUiSnapshot,
    state: &mut AudioStudioCanvasState,
    ui: &mut egui::Ui,
    actions: &mut Vec<AudioStudioUiAction>,
) {
    ui.label(mono_label("Sources"));
    add_node_button(
        ui,
        snapshot,
        state,
        actions,
        "Microphone",
        "microphone",
        AudioNodeKind::Microphone { device_id: None },
    );
    add_node_button(
        ui,
        snapshot,
        state,
        actions,
        "System audio (TTS-safe)",
        "system-audio",
        AudioNodeKind::SystemAudio {
            capture: SystemAudioCapture::Endpoint {
                device_id: None,
                capture_policy: SystemCapturePolicy::SuppressDuringOwnTts,
            },
        },
    );
    add_node_button(
        ui,
        snapshot,
        state,
        actions,
        "Text to speech",
        "tts",
        AudioNodeKind::TextToSpeech,
    );
    add_node_button(
        ui,
        snapshot,
        state,
        actions,
        "Media / BGM",
        "media",
        AudioNodeKind::Media {
            source: None,
            loop_playback: true,
        },
    );
    ui.separator();
    ui.label(mono_label("Routing / DSP"));
    add_node_button(
        ui,
        snapshot,
        state,
        actions,
        "Mixer",
        "mixer",
        AudioNodeKind::Mixer,
    );
    for (label, slug, processor) in [
        ("Gain", "gain", AudioProcessor::Gain { gain_db: 0.0 }),
        (
            "Noise gate",
            "noise-gate",
            AudioProcessor::NoiseGate {
                threshold_db: -45.0,
            },
        ),
        (
            "Compressor",
            "compressor",
            AudioProcessor::Compressor {
                threshold_db: -18.0,
                ratio: 3.0,
            },
        ),
        (
            "Limiter",
            "limiter",
            AudioProcessor::Limiter { ceiling_db: -1.0 },
        ),
        (
            "Ducker (sidechain)",
            "ducker",
            AudioProcessor::Ducker {
                attenuation_db: -14.0,
            },
        ),
    ] {
        add_node_button(
            ui,
            snapshot,
            state,
            actions,
            label,
            slug,
            AudioNodeKind::Processing { processor },
        );
    }
    ui.separator();
    ui.label(mono_label("Outputs"));
    add_node_button(
        ui,
        snapshot,
        state,
        actions,
        "ASR input",
        "asr",
        AudioNodeKind::AsrTap,
    );
    add_node_button(
        ui,
        snapshot,
        state,
        actions,
        "Monitor / headphones",
        "monitor",
        AudioNodeKind::MonitorOutput { device_id: None },
    );
    add_node_button(
        ui,
        snapshot,
        state,
        actions,
        "App microphone output",
        "game-microphone",
        AudioNodeKind::GameMicrophoneOutput {
            device_id: None,
            voicemeeter_bus: None,
            follow_tts: false,
        },
    );
}

#[allow(clippy::too_many_arguments)]
fn add_node_button(
    ui: &mut egui::Ui,
    snapshot: &AudioStudioUiSnapshot,
    state: &mut AudioStudioCanvasState,
    actions: &mut Vec<AudioStudioUiAction>,
    label: &str,
    slug: &str,
    kind: AudioNodeKind,
) {
    if !components::button(ui, label).clicked() {
        return;
    }
    let id = unique_node_id(&snapshot.selected_graph, slug);
    let mut node = AudioNode::new(id, label, kind);
    let preferred = state.add_node_center.take();
    let position = state.new_node_position(
        snapshot.selected_graph.nodes.iter().map(|node| {
            Rect::from_min_size(Pos2::new(node.position.x, node.position.y), node_size(node))
        }),
        node_size(&node),
        preferred,
        16.0,
    );
    node.position = GraphPosition {
        x: position[0],
        y: position[1],
    };
    let was_empty = snapshot.selected_graph.nodes.is_empty();
    state.history.push(snapshot.selected_graph.clone());
    state.select_node(node.id.clone(), false);
    actions.push(AudioStudioUiAction::AddNode(node));
    if was_empty {
        state.canvas.fit_pending = true;
    }
    ui.close();
}

fn unique_node_id(graph: &AudioGraph, slug: &str) -> String {
    if !graph.nodes.iter().any(|node| node.id.0 == slug) {
        return slug.to_owned();
    }
    (2..)
        .map(|suffix| format!("{slug}-{suffix}"))
        .find(|candidate| graph.nodes.iter().all(|node| node.id.0 != *candidate))
        .expect("an unbounded numeric suffix always has an unused value")
}

fn render_game_microphone_status(snapshot: &AudioStudioUiSnapshot, ui: &mut egui::Ui) {
    let game_microphone = snapshot
        .selected_graph
        .nodes
        .iter()
        .find(|node| matches!(node.kind, AudioNodeKind::GameMicrophoneOutput { .. }));
    let Some(game_microphone) = game_microphone else {
        status_text(ui, "No app microphone output", MUTED);
        return;
    };
    if snapshot
        .host_audio
        .capabilities
        .game_microphone_without_external_driver
    {
        status_text(ui, "App microphone output · Built in", SUCCESS);
        return;
    }
    let candidates = snapshot
        .host_audio
        .devices
        .iter()
        .filter(|device| {
            device.role == AudioDeviceRole::GameMicrophoneSink && !device.id.0.trim().is_empty()
        })
        .collect::<Vec<_>>();
    if let Some(selected) = game_microphone.kind.selected_device()
        && let Some(device) = candidates.iter().find(|device| &device.id == selected)
    {
        status_text(ui, &format!("Virtual mic · {}", device.name), SUCCESS);
        return;
    }
    match candidates.as_slice() {
        [device] => status_text(
            ui,
            &format!("Virtual mic · Automatic · {}", device.name),
            SUCCESS,
        ),
        [] => {
            status_text(ui, "Virtual microphone required", ERROR);
            ui.label(
                RichText::new(
                    "Install or select a virtual input so another app can receive this mixed route",
                )
                .size(10.0)
                .color(ERROR),
            );
        }
        devices => status_text(
            ui,
            &format!(
                "Select a virtual mic feed · {} {}",
                devices.len(),
                if devices.len() == 1 {
                    "output"
                } else {
                    "outputs"
                }
            ),
            WARNING,
        ),
    }
}

fn render_voicemeeter_status(
    snapshot: &AudioStudioUiSnapshot,
    voicemeeter: &VoiceMeeterSnapshot,
    ui: &mut egui::Ui,
) {
    let route_uses_voicemeeter = snapshot.selected_graph.nodes.iter().any(|node| {
        voicemeeter_target(node, &snapshot.host_audio).is_some()
            || node.kind.selected_device().is_some_and(|selected| {
                snapshot
                    .host_audio
                    .devices
                    .iter()
                    .any(|device| &device.id == selected && device.requires_voicemeeter())
            })
    });
    if voicemeeter.running {
        status_text(ui, "VoiceMeeter · Running", SUCCESS);
    } else if route_uses_voicemeeter {
        status_text(ui, "VoiceMeeter · Will start with the route", WARNING);
    } else {
        status_text(ui, "VoiceMeeter · Installed · Not needed", MUTED);
    }
}

fn render_voicemeeter_advanced(voicemeeter: &VoiceMeeterSnapshot, ui: &mut egui::Ui) {
    ui.add_space(3.0);
    egui::CollapsingHeader::new(
        RichText::new("Advanced VoiceMeeter details")
            .size(10.0)
            .color(MUTED),
    )
    .default_open(false)
    .show(ui, |ui| {
        let edition = match voicemeeter.edition {
            VoiceMeeterEdition::Standard => "Standard",
            VoiceMeeterEdition::Banana => "Banana",
            VoiceMeeterEdition::Potato => "Potato",
        };
        let version = voicemeeter
            .version
            .as_deref()
            .unwrap_or("version unavailable");
        ui.label(
            RichText::new(format!("{edition} · {version}"))
                .size(12.0)
                .color(MUTED),
        );
        let buses = [VoiceMeeterBus::B1, VoiceMeeterBus::B2, VoiceMeeterBus::B3]
            .into_iter()
            .filter(|bus| voicemeeter.supports_bus(*bus))
            .map(|bus| bus.label())
            .collect::<Vec<_>>()
            .join(" / ");
        ui.label(
            RichText::new(format!(
                "{} XRTranslate {} · microphone targets {buses}",
                voicemeeter.inputs.len(),
                if voicemeeter.inputs.len() == 1 {
                    "input"
                } else {
                    "inputs"
                }
            ))
            .size(12.0)
            .color(MUTED),
        );
    });
}

fn route_lifecycle_chip(
    ui: &mut egui::Ui,
    lifecycle: &AudioStudioLifecycle,
    language: crate::i18n::UiLanguage,
) {
    let (label, color) = match lifecycle {
        AudioStudioLifecycle::Inactive => return,
        AudioStudioLifecycle::Activating { .. } => ("Applying…", WARNING),
        AudioStudioLifecycle::Active { .. } => ("Live", SUCCESS),
        AudioStudioLifecycle::Deactivating { .. } => ("Stopping…", WARNING),
        AudioStudioLifecycle::Error { .. } => ("Error", ERROR),
    };
    ui.label(RichText::new(tr(language, label)).small().color(color).strong());
}

fn workflow_status_chip(ui: &mut egui::Ui, running: bool) {
    let (label, color) = if running {
        ("Translation running", SUCCESS)
    } else {
        ("Translation stopped", MUTED)
    };
    ui.label(RichText::new(label).color(color))
        .on_hover_text("Start recognition from the Translation page.");
}

fn status_text(ui: &mut egui::Ui, text: &str, color: Color32) {
    ui.label(RichText::new(text).size(12.0).color(color).strong());
}

fn mono_label(text: &str) -> RichText {
    RichText::new(text).size(12.0).color(MUTED).strong()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixer_channel_label_traces_through_processing_stages_to_source() {
        let graph = crate::audio_studio::default_graph();
        let mic_gain_id = NodeId("gain-mic-game".into());
        let bgm_gain_id = NodeId("gain-bgm-game".into());
        let tts_gain_id = NodeId("gain-tts-game".into());
        assert_eq!(mixer_channel_label(&graph, &mic_gain_id), "Microphone");
        assert_eq!(
            mixer_channel_label(&graph, &bgm_gain_id),
            "BGM / application audio"
        );
        assert_eq!(mixer_channel_label(&graph, &tts_gain_id), "TTS");
    }

    #[test]
    fn default_graph_nodes_remain_in_positive_canvas_coordinates() {
        let graph = crate::audio_studio::default_graph();
        let bounds = graph_bounds(&graph, &HostAudioSnapshot::default()).unwrap();
        assert!(bounds.left() >= 0.0, "expected nonnegative left bound, got {}", bounds.left());
        assert!(bounds.top() >= 0.0, "expected nonnegative top bound, got {}", bounds.top());
    }
}
