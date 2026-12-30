//! The computed style of an element.

use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;

use crate::animation::Timing;
use crate::background::Layers;
use crate::color::Color;
use crate::grid::{MAX_AREA_NAMES, MAX_AREAS, MAX_TRACKS};
use crate::values::Length;

/// One `grid-template-columns` track: a fixed length or a flex factor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GridTrack {
    pub length: Length,
    /// `1fr` → 1000; zero for `auto` and fixed tracks.
    pub fr: i32,
    /// Smallest size in pixels, from `minmax()`; negative for what the
    /// contents need, `i32::MAX` for a track of one size.
    pub min: i32,
    /// The limit of `fit-content()`; `i32::MAX` for none.
    pub cap: i32,
}

impl GridTrack {
    pub const AUTO: GridTrack = GridTrack {
        length: Length::Auto,
        fr: 0,
        min: -1,
        cap: i32::MAX,
    };
}

/// One layer of `box-shadow`, all lengths in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoxShadow {
    pub dx: i32,
    pub dy: i32,
    pub blur: i32,
    pub spread: i32,
    pub color: Color,
    pub inset: bool,
}

/// `object-fit`: how a replaced element fills its content box.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ObjectFit {
    /// Stretch to the box (the initial value).
    #[default]
    Fill,
    /// Keep the aspect ratio and fit inside the box.
    Contain,
    /// Keep the aspect ratio and cover the box (the overflow is cropped).
    Cover,
    /// Natural size, centred (cropped when it does not fit).
    None,
    /// `contain`, but never scaled above the natural size.
    ScaleDown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Display {
    Block,
    Inline,
    /// `inline-block` (and `inline-flex`/`inline-grid`): a block box placed
    /// in the line like a word.
    InlineBlock,
    ListItem,
    None,
    Table,
    /// `thead`, `tbody`, `tfoot`.
    TableRowGroup,
    TableRow,
    TableCell,
    /// No box of its own: the children take its place.
    Contents,
}

/// `vertical-align`, as far as table cells use it (`baseline` is laid out
/// as `top`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerticalAlign {
    Baseline,
    Top,
    Middle,
    Bottom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAlign {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhiteSpace {
    Normal,
    NoWrap,
    Pre,
    PreWrap,
    PreLine,
}

impl WhiteSpace {
    /// Runs of spaces become one.
    pub fn collapses(self) -> bool {
        matches!(
            self,
            WhiteSpace::Normal | WhiteSpace::NoWrap | WhiteSpace::PreLine
        )
    }

    /// Line breaks in the text are kept.
    pub fn keeps_breaks(self) -> bool {
        !matches!(self, WhiteSpace::Normal | WhiteSpace::NoWrap)
    }

    /// Lines break where they are full.
    pub fn wraps(self) -> bool {
        !matches!(self, WhiteSpace::NoWrap | WhiteSpace::Pre)
    }
}

/// `text-transform`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextTransform {
    None,
    Uppercase,
    Lowercase,
    Capitalize,
}

/// `fill` / `stroke` of a drawing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SvgPaint {
    /// The page says nothing, or names a gradient of the drawing.
    Unset,
    None,
    Color(Color),
}

/// `list-style-type`: the marker of a list item.
// shortcut: strings and `@counter-style` names keep the marker there was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListStyle {
    None,
    Disc,
    Circle,
    Square,
    Decimal,
    LeadingZero,
    Alpha { upper: bool },
    Roman { upper: bool },
}

/// `container-type`: what `@container` can ask of the box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Container {
    None,
    InlineSize,
    Size,
}

/// `position`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Position {
    Static,
    Relative,
    Absolute,
    Fixed,
    /// Stays in the flow; its offsets only matter while scrolling.
    Sticky,
}

/// `justify-content` along the main axis of a flex container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Justify {
    Start,
    End,
    Center,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
}

/// `align-items` / `align-self` across the main axis (`baseline` is laid
/// out as `start`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Stretch,
    Start,
    End,
    Center,
}

/// How lines are broken and drawn under, over and behind text. All inherited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextExtras {
    /// `overflow-wrap`: 0 between words only, 1 `break-word`, 2 `anywhere`,
    /// which also counts for min-content.
    pub wrap: u8,
    /// `word-break`, on the same scale (`break-all` is 2).
    pub word_break: u8,
    /// `font-variant: small-caps`.
    pub small_caps: bool,
    /// `text-wrap: balance`.
    pub balance: bool,
    /// `text-decoration-color`; `None` is the text's.
    pub line_color: Option<Color>,
    pub line_style: LineStyle,
    /// `text-decoration-thickness` in pixels; 0 is the font's.
    pub thickness: i16,
    /// `text-underline-offset` in pixels.
    pub offset: i16,
    /// `text-shadow`, topmost first.
    pub shadows: Option<Rc<[TextShadow]>>,
}

impl TextExtras {
    pub const NONE: Self = Self {
        wrap: 0,
        word_break: 0,
        small_caps: false,
        balance: false,
        line_color: None,
        line_style: LineStyle::Solid,
        thickness: 0,
        offset: 0,
        shadows: None,
    };
}

/// Most shadows one text keeps, which bounds what painting it costs.
pub const MAX_TEXT_SHADOWS: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextShadow {
    pub x: i32,
    pub y: i32,
    pub blur: i32,
    pub color: Color,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineStyle {
    Solid,
    Double,
    Dotted,
    Dashed,
    Wavy,
}

/// Flex container properties (`display: flex`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Flex {
    /// `align-items: baseline`: in a row, first baselines line up.
    pub baseline: bool,
    /// `flex-direction: column | column-reverse`.
    pub column: bool,
    /// `row-reverse` / `column-reverse`.
    pub reverse: bool,
    /// `flex-wrap: wrap | wrap-reverse`.
    pub wrap: bool,
    /// `wrap-reverse`: the lines stack from the other side.
    pub wrap_reverse: bool,
    pub justify: Justify,
    pub align: Align,
    /// `align-content`; `None` shares the free space out (`stretch`).
    pub lines: Option<Justify>,
    /// `justify-items` (grid only).
    pub justify_items: Align,
    /// `row-gap`, `column-gap`.
    pub gap: [Length; 2],
}

impl Flex {
    pub const INITIAL: Flex = Flex {
        baseline: false,
        column: false,
        reverse: false,
        wrap: false,
        wrap_reverse: false,
        justify: Justify::Start,
        align: Align::Stretch,
        lines: None,
        justify_items: Align::Stretch,
        gap: [Length::Px(0); 2],
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BorderSide {
    pub width: i32,
    pub visible: bool,
    /// `None` = `currentColor`, resolved at the end of the cascade.
    pub color: Option<Color>,
    /// `dashed` (3) or `dotted` (1) as dash length in widths; 0 is solid.
    pub dash: u8,
}

impl BorderSide {
    /// Width used for layout and painting (0 unless a visible style is set).
    pub fn used_width(&self) -> i32 {
        if self.visible { self.width } else { 0 }
    }
}

const BORDER_NONE: BorderSide = BorderSide {
    width: 3,
    visible: false,
    color: None,
    dash: 0,
};

/// The explicit grid of a container: `grid-template-columns`, `-rows` and
/// `-areas`. Shared, because few elements have one and it is large.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GridTemplate {
    /// `grid-template-columns` (up to six tracks).
    pub columns: [GridTrack; MAX_TRACKS],
    pub column_count: u8,
    /// `repeat(auto-fill | auto-fit, …)` columns: minimum width, `auto-fit`.
    pub auto_repeat: Option<(i32, bool)>,
    /// `grid-template-rows` (up to six tracks).
    pub rows: [GridTrack; MAX_TRACKS],
    pub row_count: u8,
    /// `grid-template-areas`: up to eight area names (32-bit FNV hashes,
    /// 0 means no name) and a 6×6 map of cells (index + 1 into the names,
    /// 0 means empty).
    pub area_names: [u32; MAX_AREA_NAMES],
    pub area_name_count: u8,
    pub area_cells: [[u8; MAX_AREAS]; MAX_AREAS],
    pub area_rows: u8,
    pub area_cols: u8,
    /// Named lines as (hash, line, side), see `line_names`.
    pub column_lines: Vec<(u32, u8, u8)>,
    pub row_lines: Vec<(u32, u8, u8)>,
    /// `grid-auto-columns` / `-rows`: the sizes of implicit tracks.
    pub auto_columns: Vec<GridTrack>,
    pub auto_rows: Vec<GridTrack>,
}

impl GridTemplate {
    const NONE: GridTemplate = GridTemplate {
        columns: [GridTrack::AUTO; MAX_TRACKS],
        column_count: 0,
        auto_repeat: None,
        rows: [GridTrack::AUTO; MAX_TRACKS],
        row_count: 0,
        area_names: [0; MAX_AREA_NAMES],
        area_name_count: 0,
        area_cells: [[0; MAX_AREAS]; MAX_AREAS],
        area_rows: 0,
        area_cols: 0,
        column_lines: Vec::new(),
        row_lines: Vec::new(),
        auto_columns: Vec::new(),
        auto_rows: Vec::new(),
    };
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComputedStyle {
    pub display: Display,
    pub color: Color,
    pub background: Color,
    pub font_size: i32,
    /// `line-height` in pixels, or `auto` for `normal` (font metrics).
    pub line_height: Length,
    /// A `line-height` without a unit, in thousandths: what is inherited
    /// instead of the length.
    pub line_factor: Option<i32>,
    /// `font-weight` of 600 or more.
    pub bold: bool,
    pub weight: u16,
    pub italic: bool,
    /// `font-family` in lower case; `None` for the browser's own.
    pub families: Option<Rc<[String]>>,
    /// `letter-spacing`, in thousandths of a pixel.
    pub letter_spacing: i32,
    /// `text-indent`: where the first line starts.
    pub text_indent: Length,
    pub underline: bool,
    /// `text-decoration: line-through`.
    pub strike: bool,
    pub text_transform: TextTransform,
    pub fill: SvgPaint,
    pub stroke: SvgPaint,
    pub text_align: TextAlign,
    pub white_space: WhiteSpace,
    pub text_extras: TextExtras,
    /// `line-clamp`: lines a block keeps; 0 keeps all.
    pub line_clamp: u8,
    /// `column-count` and `column-width` in pixels; 0 is `auto`.
    pub columns: (u8, i32),
    /// `column-span: all`.
    pub column_span: bool,
    /// `break-inside: avoid`.
    pub avoid_break: bool,
    pub column_rule: BorderSide,
    /// top, right, bottom, left.
    pub margin: [Length; 4],
    pub padding: [Length; 4],
    pub border: [BorderSide; 4],
    pub width: Length,
    pub height: Length,
    /// `object-fit` for replaced elements (`<img>`).
    pub object_fit: ObjectFit,
    /// `box-shadow`, topmost first; `None` when there is none.
    pub shadows: Option<Rc<Vec<BoxShadow>>>,
    /// A ring outside the border box that takes no room, and its distance
    /// from it.
    pub outline: BorderSide,
    pub outline_offset: i32,
    /// `min-width`, `min-height`; `auto` when unset.
    pub min_size: [Length; 2],
    /// `max-width`, `max-height`; `auto` means `none`.
    pub max_size: [Length; 2],
    /// `aspect-ratio`: width over height in thousandths.
    pub aspect_ratio: Option<i32>,
    /// Flex `order`.
    pub order: i32,
    /// `box-sizing: border-box`: sizes include padding and border.
    pub border_box: bool,
    /// `text-overflow: ellipsis`.
    pub ellipsis: bool,
    /// Background images.
    pub layers: Option<Rc<Layers>>,
    /// `mask`: the box shows only through these images.
    pub mask: Option<Rc<Layers>>,
    /// `background-clip: text`: the background paints the glyphs.
    pub clip_text: bool,
    /// Set by layout on a block in block flow that lets its children's
    /// margins out.
    pub margin_through: bool,
    /// Which of `width`, `min-width`, `max-width` (bits 0 to 2) were given
    /// in `ch`: layout corrects them with the font's own `0`.
    pub ch: u8,
    /// Transforms that turn or skew, `clip-path`, filters and blending.
    pub effects: Option<Rc<crate::Effects>>,
    /// `list-style-type` (inherited).
    pub list_style: ListStyle,
    /// `appearance: none`: a control shows none of its own glyphs.
    pub no_appearance: bool,
    /// `accent-color` (inherited; `None` is `auto`).
    pub accent: Option<Color>,
    /// `clear`: 1 left, 2 right, 3 both.
    pub clear: u8,
    /// `border-collapse: collapse` (inherited).
    pub border_collapse: bool,
    /// `table-layout: fixed`.
    pub table_fixed: bool,
    /// `counter-reset`, `counter-increment` and `counter-set`, as written.
    pub counters: [Option<Rc<str>>; 3],
    /// Further items of comma-separated `animation` / `transition` lists.
    pub more_animations: [Timing; 2],
    pub more_transitions: [Timing; 2],
    pub animation: Timing,
    pub transition: Timing,
    /// `transform: translate()`; percentages are of the box itself.
    pub translate: [Length; 2],
    /// A transform, even one that moves nothing, or `isolation: isolate`:
    /// each makes a stacking context.
    pub stacks: bool,
    /// `transform: scale()` in thousandths.
    pub scale: [i32; 2],
    /// `display: grid`: children are placed in the columns below.
    pub grid_container: bool,
    /// Explicit grid; `None` until a `grid-template-*` property sets it.
    pub grid_template: Option<Rc<GridTemplate>>,
    /// `grid-column`/`grid-row`: 1-based start line (0: auto) and span.
    pub grid_column_start: u8,
    pub grid_column_span: u8,
    pub grid_row_start: u8,
    pub grid_row_span: u8,
    /// `grid-auto-flow: column` (items fill columns before rows).
    pub grid_flow_column: bool,
    /// `grid-area: <name>`: hash of the requested area (0: none).
    pub grid_area_name: u32,
    /// Line names asked for: row start and end, column start and end.
    pub grid_named: [u32; 4],
    pub grid_flow_dense: bool,
    pub vertical_align: VerticalAlign,
    /// `border-spacing` in px (inherited; one value for both axes).
    pub border_spacing: i32,
    pub position: Position,
    /// `top`, `right`, `bottom`, `left` (for positioned boxes).
    pub offsets: [Length; 4],
    /// `z-index`: paint order for positioned boxes (`None`: auto).
    pub z_index: Option<i32>,
    /// `display: flex`: the box lays its children out as flex items.
    pub flex_container: bool,
    /// `display: flow-root`: it keeps its floats to itself.
    pub flow_root: bool,
    pub flex: Flex,
    /// `flex-grow` and `flex-shrink` in thousandths (`1` → 1000).
    pub grow: i32,
    pub shrink: i32,
    /// `flex-basis` (`auto` → use `width`/`height`).
    pub basis: Length,
    pub align_self: Option<Align>,
    /// `align-self: baseline`.
    pub self_baseline: bool,
    pub justify_self: Option<Align>,
    /// `float: left | right` (laid out as a shrink-to-fit block).
    pub float: Option<TextAlign>,
    /// `visibility: visible` (inherited): hidden boxes keep their space
    /// but are not painted.
    pub visible: bool,
    /// `opacity` from 0 to 255 (0: the box and its contents are not painted).
    pub opacity: u8,
    /// `overflow: hidden | clip` (content past a fixed height is dropped).
    pub clips: bool,
    /// The same across: `overflow-x` other than `visible`.
    pub clips_x: bool,
    /// `overflow-y: auto | scroll`: layout cuts the box if it is small.
    pub scrolls: bool,
    /// `clip` or `clip-path` leaves nothing to see (text for screen readers).
    pub clipped_away: bool,
    pub container: Container,
    /// `container-name`.
    pub container_names: Option<Rc<Vec<String>>>,
    /// `color-scheme: dark` (inherited): which side `light-dark()` takes.
    pub dark: bool,
    /// `border-radius`: top-left, top-right, bottom-right, bottom-left.
    // shortcut: corners are circular; the values after `/` are ignored.
    pub radius: [Length; 4],
    /// `object-position`; also how `object-fit` centres by default.
    pub object_position: [Length; 2],
}

/// A computed style shared between the cascade, the boxes and their text runs:
/// it is large, and layout passes it down at every nesting level.
pub type Style = Rc<ComputedStyle>;

/// `style` with some properties changed.
pub fn restyle(style: &Style, change: impl FnOnce(&mut ComputedStyle)) -> Style {
    let mut style = Rc::clone(style);
    change(Rc::make_mut(&mut style));
    style
}

impl Default for ComputedStyle {
    fn default() -> Self {
        Self::INITIAL
    }
}

impl ComputedStyle {
    pub fn grid(&self) -> &GridTemplate {
        static NONE: GridTemplate = GridTemplate::NONE;
        self.grid_template.as_deref().unwrap_or(&NONE)
    }

    /// Whether an animation or a transition may change its `scale`.
    pub fn rescales(&self) -> bool {
        let mut animations = [self.animation].into_iter().chain(self.more_animations);
        let mut transitions = [self.transition].into_iter().chain(self.more_transitions);
        animations.any(|t| t.name != 0)
            || transitions.any(|t| t.duration > 0 && t.property & crate::mix::TRANSFORM != 0)
    }

    pub fn effects_mut(&mut self) -> &mut crate::Effects {
        Rc::make_mut(
            self.effects
                .get_or_insert_with(|| Rc::new(crate::Effects::NONE)),
        )
    }

    pub fn grid_mut(&mut self) -> &mut GridTemplate {
        Rc::make_mut(
            self.grid_template
                .get_or_insert_with(|| Rc::new(GridTemplate::NONE)),
        )
    }

    pub const INITIAL: ComputedStyle = ComputedStyle {
        display: Display::Inline,
        color: Color::BLACK,
        background: Color::TRANSPARENT,
        font_size: 16,
        line_height: Length::Auto,
        line_factor: None,
        bold: false,
        weight: 400,
        italic: false,
        families: None,
        letter_spacing: 0,
        text_indent: Length::Px(0),
        underline: false,
        strike: false,
        text_transform: TextTransform::None,
        fill: SvgPaint::Unset,
        stroke: SvgPaint::Unset,
        text_align: TextAlign::Left,
        white_space: WhiteSpace::Normal,
        text_extras: TextExtras::NONE,
        line_clamp: 0,
        columns: (0, 0),
        column_span: false,
        avoid_break: false,
        column_rule: BorderSide {
            width: 3,
            ..BORDER_NONE
        },
        margin: [Length::Px(0); 4],
        padding: [Length::Px(0); 4],
        border: [BORDER_NONE; 4],
        width: Length::Auto,
        height: Length::Auto,
        object_fit: ObjectFit::Fill,
        shadows: None,
        outline: BORDER_NONE,
        outline_offset: 0,
        min_size: [Length::Auto; 2],
        max_size: [Length::Auto; 2],
        aspect_ratio: None,
        order: 0,
        border_box: false,
        ellipsis: false,
        layers: None,
        mask: None,
        clip_text: false,
        margin_through: false,
        ch: 0,
        effects: None,
        list_style: ListStyle::Disc,
        no_appearance: false,
        accent: None,
        clear: 0,
        border_collapse: false,
        table_fixed: false,
        counters: [None, None, None],
        more_animations: [Timing::NONE; 2],
        more_transitions: [Timing::NONE; 2],
        animation: Timing::NONE,
        transition: Timing::NONE,
        translate: [Length::Px(0); 2],
        stacks: false,
        scale: [1000; 2],
        grid_container: false,
        grid_template: None,
        grid_column_start: 0,
        grid_column_span: 1,
        grid_row_start: 0,
        grid_row_span: 1,
        grid_flow_column: false,
        grid_area_name: 0,
        grid_named: [0; 4],
        grid_flow_dense: false,
        vertical_align: VerticalAlign::Baseline,
        border_spacing: 0,
        position: Position::Static,
        offsets: [Length::Auto; 4],
        z_index: None,
        flex_container: false,
        flow_root: false,
        flex: Flex::INITIAL,
        grow: 0,
        shrink: 1000,
        basis: Length::Auto,
        align_self: None,
        self_baseline: false,
        justify_self: None,
        float: None,
        visible: true,
        opacity: 255,
        clips: false,
        clips_x: false,
        scrolls: false,
        clipped_away: false,
        container: Container::None,
        container_names: None,
        dark: false,
        radius: [Length::Px(0); 4],
        object_position: [Length::Percent(50_000); 2],
    };

    /// `position: absolute | fixed`: taken out of the normal flow.
    pub fn out_of_flow(&self) -> bool {
        matches!(self.position, Position::Absolute | Position::Fixed)
    }

    /// Whether this item lines its first baseline up with its siblings',
    /// given the container's `align-items`.
    pub fn on_baseline(&self, items: &Flex) -> bool {
        match self.align_self {
            Some(_) => self.self_baseline,
            None => items.baseline,
        }
    }

    /// Initial values with inherited properties taken from `parent`.
    pub fn inherit_from(parent: &ComputedStyle) -> Self {
        Self {
            color: parent.color,
            font_size: parent.font_size,
            line_height: parent.line_height,
            line_factor: parent.line_factor,
            bold: parent.bold,
            weight: parent.weight,
            italic: parent.italic,
            families: parent.families.clone(),
            letter_spacing: parent.letter_spacing,
            text_indent: parent.text_indent,
            underline: parent.underline,
            strike: parent.strike,
            text_transform: parent.text_transform,
            fill: parent.fill,
            stroke: parent.stroke,
            text_align: parent.text_align,
            white_space: parent.white_space,
            text_extras: parent.text_extras.clone(),
            list_style: parent.list_style,
            accent: parent.accent,
            border_collapse: parent.border_collapse,
            border_spacing: parent.border_spacing,
            visible: parent.visible,
            dark: parent.dark,
            ..Self::INITIAL
        }
    }
}
