//! The board view's signals: the style new elements take, the layers
//! panel's rows, the popups, the "Meaning" section, the text box, and a
//! pane's whole set (`PaneUi`).

use super::*;

/// The style new elements take, and what the context bar shows: one set for
/// the window, like the tool. Selecting elements loads the first one's style
/// here; changing a value writes it to every selected element too.
#[derive(Clone, Copy)]
pub struct StyleUi {
    pub stroke: Signal<String>,
    /// `None`: no fill.
    pub fill: Signal<Option<String>>,
    pub width: Signal<f32>,
    pub opacity: Signal<f32>,
    pub dash: Signal<Dash>,
    pub font_size: Signal<f32>,
    pub align: Signal<Align>,
    /// The arrow tool's heads (the line tool draws none).
    pub heads: Signal<ArrowHeads>,
    /// Per viewer (contract section 4): the grid shown, and snapping to it.
    pub grid: Signal<bool>,
    pub snap: Signal<bool>,
    /// The navigator (the map in the bottom right corner) shown on every
    /// board.
    pub map: Signal<bool>,
    /// Each tool rail flyout's face: the tool last used from it
    /// (docs/DRAWING_CONTRACT.md section 4), by flyout, for this session.
    pub faces: Signal<Vec<Tool>>,
    /// Which square of the color well is in front (the one a picked color
    /// goes to).
    pub front: Signal<rail::Well>,
    /// The colors last picked, newest first.
    pub recent: Signal<Vec<String>>,
    /// Stroke ends and corners (`None`: the kind's own, round).
    pub cap: Signal<Option<pimble_board::Cap>>,
    pub join: Signal<Option<pimble_board::Join>>,
    /// The miter limit, for mitered corners.
    pub miter: Signal<f32>,
    /// A custom dash pattern as typed (`"6 3 1 3"`, board units); empty for
    /// the dash preset.
    pub dash_text: Signal<String>,
    /// A rectangle's corner radius, board units.
    pub radius: Signal<f32>,
    /// A polygon's sides.
    pub sides: Signal<u32>,
    /// A star's points, and its inner radius as a fraction of its outer.
    pub points: Signal<u32>,
    pub inner: Signal<f32>,
    /// The fill rule of a selected path.
    pub rule: Signal<pimble_board::PathRule>,
    /// The Pencil's fitting tolerance, logical pixels at the zoom it is
    /// drawn at (`rail::SMOOTHING`).
    pub smoothing: Signal<f32>,
    /// The fill's and the stroke's gradient (`None`: a solid color, the
    /// `fill`/`stroke` above), what new elements take and the selection
    /// shows (docs/DRAWING_CONTRACT.md, "Built in wave 3 (UI)").
    pub fill_gradient: Signal<Option<pimble_board::Gradient>>,
    pub stroke_gradient: Signal<Option<pimble_board::Gradient>>,
    /// The stop picked on the well's stop bar.
    pub stop: Signal<usize>,
    /// The Brush's preset, by name (the highlighter's is the Highlighter
    /// tool's own).
    pub brush: Signal<&'static str>,
    /// Each preset's settings as the context bar left them, in
    /// `pimble_board::PRESETS` order (docs/DRAWING_CONTRACT.md, "Built in
    /// wave 4 (UI)").
    pub brushes: Signal<Vec<pimble_board::BrushSettings>>,
    /// The eraser's size in paint layers, board units.
    pub eraser_size: Signal<f32>,
    /// The Fill's tolerance (0 to 1) and whether it fills only what
    /// touches the seed (docs/DRAWING_CONTRACT.md, "Built in wave 5 (UI)").
    pub tolerance: Signal<f32>,
    pub contiguous: Signal<bool>,
    /// Smudge's and Blur's size, board units, and their strength (0 to 1).
    pub retouch_size: Signal<f32>,
    pub strength: Signal<f32>,
    /// Text's font: family, bold, italic (docs/DRAWING_WAVE6_CONTRACT.md
    /// section 4, "Built: map lettering").
    pub font: Signal<pimble_board::FontFamily>,
    pub bold: Signal<bool>,
    pub italic: Signal<bool>,
    /// Letter spacing in em.
    pub tracking: Signal<f32>,
    /// The halo's width as a fraction of the font size (0: none; written as
    /// board units, `rail::HALOS`) and its color.
    pub halo: Signal<f32>,
    pub halo_color: Signal<String>,
    /// The first selected element is a text set along a path: where along
    /// it (0 to 1) and on which side.
    pub on_path: Signal<bool>,
    pub along_offset: Signal<f32>,
    pub along_side: Signal<pimble_board::AlongSide>,
    /// The Stamp's symbol and settings (docs/DRAWING_WAVE6_CONTRACT.md
    /// section 2), which Scatter in Shape takes too.
    pub stamp: stamp::StampUi,
    /// The first selected element's feather, board units
    /// (docs/DRAWING_WAVE6_CONTRACT.md section 3): what the slider shows.
    pub feather: Signal<f32>,
}

impl StyleUi {
    pub fn new() -> Self {
        Self {
            stroke: Signal::new(DEFAULT_COLOR.to_string()),
            fill: Signal::new(None),
            width: Signal::new(DEFAULT_WIDTH),
            opacity: Signal::new(1.0),
            dash: Signal::new(Dash::Solid),
            font_size: Signal::new(DEFAULT_FONT_SIZE),
            align: Signal::new(Align::Left),
            heads: Signal::new(ArrowHeads::End),
            grid: Signal::new(false),
            snap: Signal::new(false),
            map: Signal::new(true),
            faces: Signal::new(rail::default_faces()),
            front: Signal::new(rail::Well::Stroke),
            recent: Signal::new(Vec::new()),
            cap: Signal::new(None),
            join: Signal::new(None),
            miter: Signal::new(pimble_board::DEFAULT_MITER),
            dash_text: Signal::new(String::new()),
            radius: Signal::new(0.0),
            sides: Signal::new(pimble_board::DEFAULT_SIDES),
            points: Signal::new(pimble_board::DEFAULT_STAR_POINTS),
            inner: Signal::new(pimble_board::DEFAULT_STAR_INNER),
            rule: Signal::new(pimble_board::PathRule::NonZero),
            smoothing: Signal::new(rail::DEFAULT_SMOOTHING),
            fill_gradient: Signal::new(None),
            stroke_gradient: Signal::new(None),
            stop: Signal::new(0),
            brush: Signal::new(pimble_board::brush::ROUND.name),
            brushes: Signal::new(paint::default_brushes()),
            eraser_size: Signal::new(paint::ERASER_SIZE),
            tolerance: Signal::new(pimble_board::paint_ops::DEFAULT_TOLERANCE),
            contiguous: Signal::new(true),
            retouch_size: Signal::new(paint::RETOUCH_SIZE),
            strength: Signal::new(pimble_board::paint_ops::DEFAULT_STRENGTH),
            font: Signal::new(pimble_board::FontFamily::Sans),
            bold: Signal::new(false),
            italic: Signal::new(false),
            tracking: Signal::new(0.0),
            halo: Signal::new(0.0),
            halo_color: Signal::new("#ffffff".to_string()),
            on_path: Signal::new(false),
            along_offset: Signal::new(0.0),
            along_side: Signal::new(pimble_board::AlongSide::Above),
            stamp: stamp::StampUi::new(),
            feather: Signal::new(0.0),
        }
    }
}

impl Default for StyleUi {
    fn default() -> Self {
        Self::new()
    }
}

/// One layer as the layers panel shows it, in the panel's order (top
/// first, a group right before what it holds).
#[derive(Debug, Clone, PartialEq)]
pub struct LayerRow {
    pub id: String,
    pub name: String,
    /// Its own flags.
    pub visible: bool,
    pub locked: bool,
    pub opacity: f32,
    /// Elements in it (none for a group).
    pub count: usize,
    pub kind: pimble_board::LayerKind,
    pub blend: pimble_board::Blend,
    /// The group it is read inside.
    pub parent: Option<String>,
    pub depth: usize,
    /// It shows (it and every group above it are visible).
    pub shown: bool,
    /// It is locked, by its own flag or a group's.
    pub held: bool,
    /// Layers directly inside it (a group's).
    pub children: usize,
    /// Its clip, as the row's tooltip says it (docs/DRAWING_WAVE6_CONTRACT.md
    /// section 1): what clips it, or why the clip it names is not in effect.
    pub clip: Option<String>,
    /// That clip is in effect.
    pub clipped: bool,
    /// Its blur and feather radii, board units (docs/DRAWING_WAVE6_CONTRACT.md
    /// section 3); 0: none.
    pub blur: f32,
    pub feather: f32,
}

impl LayerRow {
    pub fn is_group(&self) -> bool {
        self.kind.is_group()
    }
}

/// The one popup a board's floating chrome has open at a time: a rail
/// flyout, the color well's picker, a menu of the context bar, the layers
/// panel's blend list. A press on the canvas closes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Popup {
    #[default]
    None,
    Flyout(usize),
    Well,
    /// The context bar's "more" menu: forward, backward, front, back.
    Arrange,
    Align,
    Blend,
    /// The context bar's pickers, each a row under the bar.
    Width,
    Dash,
    Heads,
    Font,
    TextAlign,
    Opacity,
    /// A live shape's parameters: corner radius, sides, star points and
    /// inner radius.
    Shape,
    /// Stroke ends and corners, and a path's fill rule.
    Detail,
    /// The Pencil's smoothing.
    Smoothing,
    /// Combining two or more elements: union, subtract, intersect, exclude.
    Combine,
    /// The brush's preset, size, opacity, flow and hardness.
    Preset,
    BrushSize,
    BrushOpacity,
    Flow,
    Hardness,
    /// The Fill's tolerance, and contiguous or everywhere.
    Tolerance,
    FillMode,
    /// Smudge's and Blur's strength.
    Strength,
    /// The Stamp's symbol (and a selected scatter's), and its settings.
    Symbol,
    Stamp,
    /// The selection's measures: sizes to type, perimeter and area
    /// (docs/MEASURE_CONTRACT.md section 4).
    Measures,
}

/// What the "Meaning" section is about: the one selected element, or else
/// the picked layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MeaningTarget {
    Element(String),
    Layer(String),
}

/// The "Meaning" section's view of its target: what it is called, its note
/// and its named fields (docs/IMAGE_MARKUP_CONTRACT.md, "Meaning").
#[derive(Debug, Clone, PartialEq)]
pub struct MeaningView {
    pub target: MeaningTarget,
    /// "Sticky note: Buy milk", "Layer: Walls".
    pub heading: String,
    pub note: String,
    pub fields: Vec<(String, String)>,
}

/// The box a text being typed sits in over the board, logical pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct TextBox {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub font_px: f32,
    pub color: String,
    pub background: String,
    pub align: Align,
}

/// What a pane's board view shows over its surface, and its floating chrome and panels, as
/// signals (logical pixels).
#[derive(Clone, Copy)]
pub struct PaneUi {
    /// Every selected element's outline.
    pub outlines: Signal<Vec<(f32, f32, f32, f32)>>,
    /// The selection's box, where the handles go; `None` without a
    /// selection that can be resized.
    pub handles: Signal<Option<(f32, f32, f32, f32)>>,
    /// How many elements are selected.
    pub selected: Signal<usize>,
    /// The marquee being dragged.
    pub marquee: Signal<Option<(f32, f32, f32, f32)>>,
    /// The layers, top first.
    pub layers: Signal<Vec<LayerRow>>,
    /// The layer new elements go into.
    pub layer: Signal<Option<String>>,
    /// The layer being renamed in place, and the name being typed.
    pub renaming: Signal<Option<String>>,
    pub rename_text: Signal<String>,
    /// The frames, for the navigator: (id, name).
    pub frames: Signal<Vec<(String, String)>>,
    /// The attribution under the pointer (contract section 6): where, and
    /// the sentence.
    pub tip: Signal<Option<(f32, f32, String)>>,
    /// The text being typed: its box, and what the input is given to hold
    /// (only when typing starts or a collaborator's typing merges in, never
    /// echoed back per keystroke: a write racing fast typing drops letters),
    /// with a count so the same text given twice is written twice.
    pub text_box: Signal<Option<TextBox>>,
    pub text_value: Signal<(u64, String)>,
    /// "Color by author" (contract section 6), a way of looking, per pane.
    pub by_author: Signal<bool>,
    /// The pointer is over the board (the markup control shows).
    pub hover: Signal<bool>,
    /// The navigator: the view's rectangle over it, logical pixels.
    pub nav_view: Signal<Option<(f32, f32, f32, f32)>>,
    /// Distinct authors on the board.
    pub authors: Signal<usize>,
    /// The node cards on the board: the node each links to, and the link.
    pub cards: Signal<Vec<(StoreId, NodeId, String)>>,
    /// The board has a picture selected (Save Original As...).
    pub picture_selected: Signal<bool>,
    /// The discussions pinned to the board, where they are on screen
    /// (logical pixels), numbered in the order they were made.
    pub pins: Signal<Vec<PinView>>,
    /// Everyone else's pointers and selections on the board
    /// (docs/PRESENCE_CONTRACT.md section 5).
    pub others: Signal<crate::presence::board::Others>,
    /// The "Meaning" section: the selected element's or the picked layer's
    /// note and fields.
    pub meaning: Signal<Option<MeaningView>>,
    /// What the note box is given to hold: only when its target changes or
    /// someone else's edit of the note arrives, never echoed per keystroke
    /// (as `text_value`), with a count so the same text given twice is.
    pub note_value: Signal<(u64, String)>,
    /// The field being edited in place: its name and what is typed.
    pub field_edit: Signal<(String, String)>,
    /// The new field being typed: its name and value.
    pub new_field: Signal<(String, String)>,
    /// The kinds of the selected elements (what the context bar offers).
    pub selected_kinds: Signal<Vec<Kind>>,
    /// The zoom, in percent of one board unit to a CSS pixel.
    pub zoom: Signal<f32>,
    /// The popup open over the board.
    pub popup: Signal<Popup>,
    /// Tab hid the panels.
    pub panels_hidden: Signal<bool>,
    /// The panels folded to their title rows: layers, meaning, frames.
    pub folded: Signal<[bool; 3]>,
    /// The layer groups folded in the layers panel (this viewer's own,
    /// never the document's).
    pub folded_groups: Signal<Vec<String>>,
    /// Layers picked besides `layer` (Ctrl or Shift clicks), for Group
    /// Layers.
    pub picked_layers: Signal<Vec<String>>,
    /// Where the last press on the board was, which says who hears keys
    /// the canvas's surface no longer does.
    pub keys: Signal<rail::Keys>,
    /// A layer row being dragged over: the row and where it would land.
    pub drop_at: Signal<Option<(String, layers::DropZone)>>,
    /// Each layer's thumbnail, a `data:` URL, by layer id (drawn again a
    /// moment after the layer changes, `paint::thumbs_due`).
    pub thumbs: Signal<HashMap<String, String>>,
    /// A Flatten or a merge drawn as pixels is under way (drawn, then its
    /// picture stored): what the layers panel says meanwhile.
    pub rasterizing: Signal<Option<&'static str>>,
    /// The canvas's symbols, as the Stamp's picker shows them.
    pub symbols: Signal<Vec<stamp::SymbolRow>>,
    /// The symbol being edited in this pane (its name): the canvas shows
    /// only its elements until Done.
    pub editing_symbol: Signal<Option<String>>,
    /// The canvas's scale, the Scale panel, readouts and the selection's
    /// measures (docs/MEASURE_CONTRACT.md).
    pub measure: measure::MeasureUi,
}

impl PaneUi {
    pub fn new() -> Self {
        Self {
            outlines: Signal::new(Vec::new()),
            pins: Signal::new(Vec::new()),
            others: Signal::new(Default::default()),
            handles: Signal::new(None),
            selected: Signal::new(0),
            marquee: Signal::new(None),
            layers: Signal::new(Vec::new()),
            layer: Signal::new(None),
            renaming: Signal::new(None),
            rename_text: Signal::new(String::new()),
            frames: Signal::new(Vec::new()),
            tip: Signal::new(None),
            text_box: Signal::new(None),
            text_value: Signal::new((0, String::new())),
            by_author: Signal::new(false),
            hover: Signal::new(false),
            nav_view: Signal::new(None),
            authors: Signal::new(0),
            cards: Signal::new(Vec::new()),
            picture_selected: Signal::new(false),
            meaning: Signal::new(None),
            note_value: Signal::new((0, String::new())),
            field_edit: Signal::new((String::new(), String::new())),
            new_field: Signal::new((String::new(), String::new())),
            selected_kinds: Signal::new(Vec::new()),
            zoom: Signal::new(100.0),
            popup: Signal::new(Popup::None),
            panels_hidden: Signal::new(false),
            folded: Signal::new([false; 3]),
            folded_groups: Signal::new(Vec::new()),
            picked_layers: Signal::new(Vec::new()),
            keys: Signal::new(rail::Keys::Canvas),
            drop_at: Signal::new(None),
            thumbs: Signal::new(HashMap::new()),
            rasterizing: Signal::new(None),
            symbols: Signal::new(Vec::new()),
            editing_symbol: Signal::new(None),
            measure: measure::MeasureUi::new(),
        }
    }
}

impl Default for PaneUi {
    fn default() -> Self {
        Self::new()
    }
}
