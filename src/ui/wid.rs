//! Names for everything on screen that can be clicked, hovered or focused.

use crate::cmd::Cmd;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub enum Wid {
    #[default]
    None,
    /// Swallows clicks without doing anything: the body of a panel.
    Solid,
    /// Closes whatever floats above the window.
    Scrim,
    /// A part of the title bar that moves the window.
    Drag,
    Minimize,
    Maximize,
    CloseWindow,
    /// A button that runs a command.
    Do(Cmd),

    Tab(u16),
    TabClose(u16),

    Side(u16),
    SideFold(u16),
    SideBlank,
    SideEdge,

    /// Pane, then part of the path.
    Crumb(u8, u8),
    CrumbNext(u8, u8),
    PathBlank(u8),
    PathField,
    PathHint(u8),
    SearchBox,
    /// The buttons of the toolbar that didn't fit.
    Overflow,

    /// Pane, then position in the list.
    Row(u8, u32),
    RowCheck(u8, u32),
    RenameField,
    Group(u8, u16),
    Head(u8, u8),
    HeadEdge(u8, u8),
    /// Empty space in a file list.
    Blank(u8),
    /// Pane, then column, then position in a folder that is shown beside the open one.
    Strip(u8, u8, u32),
    StripBlank(u8, u8),
    /// The right edge of a column.
    StripEdge(u8, u8),
    FilterClear(u8),
    PaneEdge,
    /// A button on a page that stands in for a file list.
    PageButton(u8, u8),

    Bar(Bar),
    PreviewEdge,

    /// Level, then item.
    Menu(u8, u16),
    /// Item, then colour, in a row of colours inside a menu.
    Swatch(u16, u8),
    PaletteField,
    PaletteRow(u16),
    /// Looks inside the folder in this row, when choosing one.
    PaletteInto(u16),
    /// One folder up, when choosing one.
    PaletteUp,
    PaletteChip(u8),
    PaletteNext,

    /// A control on a page or in a dialog, numbered as it was drawn.
    Act(u16),
    Slide(u16),
    /// A row of a long list in a dialog, and the box to tick in it.
    Line(u32),
    LineCheck(u32),
    /// The handle of a row in a list that can be put in another order: the list, then the row.
    Grip(u16, u16),
    Field(&'static str),
    DialogOk,
    DialogCancel,
    DialogOther,

    ToastAction(u32),
    ToastClose(u32),
    JobStop(u32),
    JobPause(u32),
    Shelf(u16),
    /// A part of what shows a file: the preview pane, or the large one above the window.
    Look(u8),
    /// An entry of a folder or archive that is being looked at.
    LookRow(u16),
    /// A link in formatted text.
    Link(u16),
    /// A task in formatted text, by its line.
    Tick(u32),
    /// A card with a note, then a part of it.
    Note(u8, u8),
    Zoom,
}

impl Wid {
    /// Which side of a split view it is on.
    pub fn side(self) -> Option<u8> {
        match self {
            Wid::Crumb(s, _) | Wid::CrumbNext(s, _) | Wid::PathBlank(s) | Wid::Row(s, _) | Wid::RowCheck(s, _) | Wid::Group(s, _) | Wid::Head(s, _) => Some(s),
            Wid::HeadEdge(s, _) | Wid::Blank(s) | Wid::Strip(s, ..) | Wid::StripBlank(s, _) | Wid::StripEdge(s, _) | Wid::FilterClear(s) | Wid::PageButton(s, _) => Some(s),
            _ => None,
        }
    }
}

/// Which scrolling area a scroll bar belongs to.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Bar {
    Side,
    Pane(u8),
    /// Pane, then column.
    Strip(u8, u8),
    Preview,
    Palette,
    Menu(u8),
    Dialog,
    /// A field with several lines.
    Field(&'static str),
    /// A card with a note.
    Note(u8),
}
