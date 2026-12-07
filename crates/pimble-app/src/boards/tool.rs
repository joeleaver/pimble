//! The board tools (contract section 4): what each is, its name, icon, key
//! and cursor.

use super::*;

// ── Tools ───────────────────────────────────────────────────────────────────

/// The board tools (contract section 4). One set for the window, on the tool
/// rail of every canvas; they act on whichever board pane has the focus.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Tool {
    #[default]
    Select,
    /// Direct select (docs/DRAWING_CONTRACT.md section 2): a path's anchors
    /// and handles.
    DirectSelect,
    Hand,
    /// The vector Pen: anchors by clicks and drags.
    Pen,
    /// Freehand, fitted to a path on release (today's pen became it,
    /// docs/DRAWING_CONTRACT.md decision 3).
    Pencil,
    /// The stamp brush (docs/DRAWING_WAVE6_CONTRACT.md section 2): places
    /// the chosen symbol along the pointer into one scatter per stroke.
    Stamp,
    /// The paint brush (docs/DRAWING_CONTRACT.md section 3), with the preset
    /// picked in the context bar.
    Brush,
    /// The brush's highlighter preset (decision 3: the highlighter became a
    /// brush preset), a face of its own in the Paint flyout: it always
    /// paints into a multiply "Highlights" layer.
    Highlighter,
    Line,
    Arrow,
    Rect,
    Ellipse,
    Diamond,
    Polygon,
    Star,
    Text,
    Step,
    Sticky,
    Connector,
    Frame,
    Eraser,
    /// Picks the color under the pointer from the composited canvas.
    Eyedropper,
    /// Flood fill in a paint layer (docs/DRAWING_CONTRACT.md section 3).
    Fill,
    /// Smudge and Blur: brushes that work the pixels of a paint layer.
    Smudge,
    Blur,
    /// Paint selections: a rectangle or a lasso of a paint layer's pixels,
    /// moved, scaled, turned or cleared.
    SelectRect,
    SelectLasso,
    /// A discussion at a point (docs/DISCUSSIONS_CONTRACT.md section 6): a
    /// pin, which is not a board element.
    Pin,
    /// Dimensions (docs/MEASURE_CONTRACT.md section 5): drag between two
    /// points to measure them; needs a scale.
    Measure,
}

impl Tool {
    /// In toolbar order.
    pub const ALL: [Tool; 29] = [
        Tool::Select,
        Tool::DirectSelect,
        Tool::Hand,
        Tool::Pen,
        Tool::Pencil,
        Tool::Stamp,
        Tool::Brush,
        Tool::Highlighter,
        Tool::Line,
        Tool::Arrow,
        Tool::Rect,
        Tool::Ellipse,
        Tool::Diamond,
        Tool::Polygon,
        Tool::Star,
        Tool::Text,
        Tool::Step,
        Tool::Sticky,
        Tool::Connector,
        Tool::Frame,
        Tool::Eraser,
        Tool::Eyedropper,
        Tool::Fill,
        Tool::Smudge,
        Tool::Blur,
        Tool::SelectRect,
        Tool::SelectLasso,
        Tool::Pin,
        Tool::Measure,
    ];

    /// The tool's letter on the keyboard (contract section 4: Spectacle's
    /// where they do not collide, docs/DRAWING_CONTRACT.md's P, A and N for
    /// the Pen, Direct select and the Pencil, B, E and I for the Brush, the
    /// Stamp Shift+S (docs/DRAWING_WAVE6_CONTRACT.md section 2), the
    /// Eraser and the Eyedropper, G, R and Shift+R for Fill, Smudge and
    /// Blur, M and L for the paint selections; so the Rectangle is U (the
    /// shapes flyout's letter), the Polygon Y, the numbered step J, and the
    /// Highlighter and the Line are Shift+B and Shift+W, variants of the
    /// Brush and the Arrow ([`Tool::shifted`]); a board only hears plain
    /// letters while it has the keyboard, so none of them reach the app's
    /// own keys).
    pub fn key(self) -> char {
        match self {
            Tool::Select => 'v',
            Tool::DirectSelect => 'a',
            Tool::Hand => 'h',
            Tool::Pen => 'p',
            Tool::Pencil => 'n',
            Tool::Stamp => 's',
            Tool::Brush => 'b',
            Tool::Highlighter => 'b',
            Tool::Line => 'w',
            Tool::Arrow => 'w',
            Tool::Rect => 'u',
            Tool::Ellipse => 'o',
            Tool::Diamond => 'd',
            Tool::Polygon => 'y',
            Tool::Star => 'k',
            Tool::Text => 't',
            Tool::Step => 'j',
            Tool::Sticky => 's',
            Tool::Connector => 'c',
            Tool::Frame => 'f',
            Tool::Eraser => 'e',
            Tool::Eyedropper => 'i',
            Tool::Fill => 'g',
            Tool::Smudge => 'r',
            Tool::Blur => 'r',
            Tool::SelectRect => 'm',
            Tool::SelectLasso => 'l',
            Tool::Pin => 'q',
            // M is the rectangle select's: the Measure tool is Shift+M.
            Tool::Measure => 'm',
        }
    }

    /// Whether the tool's key is its letter with Shift: a variant of the
    /// tool the plain letter picks.
    pub fn shifted(self) -> bool {
        matches!(self, Tool::Highlighter | Tool::Line | Tool::Blur | Tool::Stamp | Tool::Measure)
    }

    /// The key as a tooltip and a menu show it: "B", "Shift+R".
    pub fn key_label(self) -> String {
        let letter = self.key().to_ascii_uppercase();
        if self.shifted() {
            format!("Shift+{letter}")
        } else {
            letter.to_string()
        }
    }

    /// The tool a plain letter picks (Shift not held).
    pub fn from_key(key: &str) -> Option<Tool> {
        Tool::from_chord(key, false)
    }

    /// The tool a letter picks, with Shift held or not: Shift with a letter
    /// that has a shifted tool picks that one; otherwise Shift changes
    /// nothing (Shift+N is still the Pencil).
    pub fn from_chord(key: &str, shift: bool) -> Option<Tool> {
        let mut chars = key.chars();
        let c = chars.next()?.to_ascii_lowercase();
        if chars.next().is_some() {
            return None;
        }
        if shift {
            if let Some(tool) = Tool::ALL.into_iter().find(|t| t.shifted() && t.key() == c) {
                return Some(tool);
            }
        }
        Tool::ALL.into_iter().find(|t| !t.shifted() && t.key() == c)
    }

    pub fn name(self) -> &'static str {
        match self {
            Tool::Select => "Select",
            Tool::DirectSelect => "Direct select",
            Tool::Hand => "Hand",
            Tool::Pen => "Pen",
            Tool::Pencil => "Pencil",
            Tool::Stamp => "Stamp",
            Tool::Brush => "Brush",
            Tool::Highlighter => "Highlighter",
            Tool::Line => "Line",
            Tool::Arrow => "Arrow",
            Tool::Rect => "Rectangle",
            Tool::Ellipse => "Ellipse",
            Tool::Diamond => "Diamond",
            Tool::Polygon => "Polygon",
            Tool::Star => "Star",
            Tool::Text => "Text",
            Tool::Step => "Numbered step",
            Tool::Sticky => "Sticky note",
            Tool::Connector => "Connector",
            Tool::Frame => "Frame",
            Tool::Eraser => "Eraser",
            Tool::Eyedropper => "Eyedropper",
            Tool::Fill => "Fill",
            Tool::Smudge => "Smudge",
            Tool::Blur => "Blur",
            Tool::SelectRect => "Rectangle select",
            Tool::SelectLasso => "Lasso select",
            Tool::Pin => "Discussion pin",
            Tool::Measure => "Measure",
        }
    }

    pub fn icon(self) -> TablerIcon {
        match self {
            Tool::Select => TablerIcon::Pointer,
            Tool::DirectSelect => TablerIcon::Vector,
            Tool::Hand => TablerIcon::HandStop,
            Tool::Pen => TablerIcon::VectorBezier2,
            Tool::Pencil => TablerIcon::Pencil,
            Tool::Stamp => TablerIcon::RubberStamp,
            Tool::Brush => TablerIcon::Brush,
            Tool::Highlighter => TablerIcon::Highlight,
            Tool::Line => TablerIcon::Line,
            Tool::Arrow => TablerIcon::ArrowUpRight,
            Tool::Rect => TablerIcon::Square,
            Tool::Ellipse => TablerIcon::Circle,
            Tool::Diamond => TablerIcon::Diamond,
            Tool::Polygon => TablerIcon::Hexagon,
            Tool::Star => TablerIcon::Star,
            Tool::Text => TablerIcon::Typography,
            Tool::Step => TablerIcon::CircleNumber1,
            Tool::Sticky => TablerIcon::Note,
            Tool::Connector => TablerIcon::Route,
            Tool::Frame => TablerIcon::Frame,
            Tool::Eraser => TablerIcon::Eraser,
            Tool::Eyedropper => TablerIcon::ColorPicker,
            Tool::Fill => TablerIcon::Bucket,
            Tool::Smudge => TablerIcon::HandFinger,
            Tool::Blur => TablerIcon::Blur,
            Tool::SelectRect => TablerIcon::Marquee2,
            Tool::SelectLasso => TablerIcon::Lasso,
            Tool::Pin => TablerIcon::MessagePlus,
            Tool::Measure => TablerIcon::RulerMeasure,
        }
    }

    /// What the tool's style controls apply to: the kind it makes (the
    /// Pencil streams a pen stroke, which becomes a path on release). The
    /// paint tools make no element.
    pub fn kind(self) -> Option<Kind> {
        Some(match self {
            Tool::Pen => Kind::Path,
            Tool::Pencil => Kind::Pen,
            Tool::Line => Kind::Line,
            Tool::Arrow => Kind::Arrow,
            Tool::Rect => Kind::Rect,
            Tool::Ellipse => Kind::Ellipse,
            Tool::Diamond => Kind::Diamond,
            Tool::Polygon => Kind::Polygon,
            Tool::Star => Kind::Star,
            Tool::Text => Kind::Text,
            Tool::Step => Kind::Step,
            Tool::Sticky => Kind::Sticky,
            Tool::Connector => Kind::Connector,
            Tool::Frame => Kind::Frame,
            Tool::Measure => Kind::Dimension,
            Tool::Select
            | Tool::DirectSelect
            | Tool::Hand
            | Tool::Eraser
            | Tool::Pin
            | Tool::Stamp
            | Tool::Brush
            | Tool::Highlighter
            | Tool::Eyedropper
            | Tool::Fill
            | Tool::Smudge
            | Tool::Blur
            | Tool::SelectRect
            | Tool::SelectLasso => return None,
        })
    }

    /// The tools that paint with a brush (docs/DRAWING_CONTRACT.md section
    /// 3): the brush cursor follows the pointer, `[` and `]` resize, Alt
    /// picks a color with the brushes that lay one down (the eraser's,
    /// the smudge's and the blur's Alt does nothing).
    pub fn paints(self) -> bool {
        matches!(self, Tool::Brush | Tool::Highlighter | Tool::Eraser | Tool::Smudge | Tool::Blur)
    }

    /// The paint selections (rectangle and lasso).
    pub fn selects_paint(self) -> bool {
        matches!(self, Tool::SelectRect | Tool::SelectLasso)
    }
}
